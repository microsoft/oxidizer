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

use std::cell::{RefCell, UnsafeCell};
use std::ffi::c_void;
use std::mem::MaybeUninit;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::pin::Pin;
use std::ptr::{self, NonNull};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Once, OnceLock, Weak};
use std::task::{Context, Poll, Wake, Waker};
use std::thread::{self, JoinHandle};
use std::{fmt, io};

use arty::io::ContextHandle;
use arty_io_core::{Cycle, Driver, DriverError, DriverOptions, DriverRole, IoContext};
use bytesbuf::raw::MemoryGuard;
use bytesbuf::{BytesBuf, BytesView};
use parking_lot::Mutex;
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

use crate::config_impl::{FileBackend, IoConfig, NetBackend};
use crate::slab::{BorrowedLocks, PinnedRegion, PinnedSlabPool, RecvPool, SlabRegistry};

const WAKE_KEY: usize = 1;
const SHUTDOWN_KEY: usize = 2;
const OP_KEY: usize = 3;
const RIO_CQ_KEY: usize = 0x5249_4F43;
pub(crate) const IORING_CQ_KEY: usize = 0x494F_5243;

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

const SUBMIT_CLOSED_BIT: usize = 1usize << (usize::BITS - 1);

#[inline]
pub(crate) fn try_begin_op_atomic(submit_state: &AtomicUsize) -> io::Result<()> {
    let prev = submit_state.fetch_add(1, Ordering::AcqRel);
    if (prev & SUBMIT_CLOSED_BIT) != 0 {
        submit_state.fetch_sub(1, Ordering::Release);
        return Err(io::Error::new(io::ErrorKind::BrokenPipe, "Windows I/O driver has shut down"));
    }
    Ok(())
}

#[inline]
pub(crate) fn end_op_atomic(submit_state: &AtomicUsize) {
    submit_state.fetch_sub(1, Ordering::Release);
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
    /// Tracks whether `RIONotify` is currently armed on `RIO_CQ`.
    /// Deferred until `WindowsIoDriver` is actually about to sleep in IOCP so
    /// busy user-space polling (`try_dequeue_ready`) avoids `RIONotify` syscalls!
    notify_armed: AtomicBool,
    pub(crate) submit_state: Arc<AtomicUsize>,
    pub(crate) rx_pool: PinnedSlabPool,
    pub(crate) tx_pool: PinnedSlabPool,
    rx_base: usize,
    rx_end: usize,
    rx_buf_id: RIO_BUFFERID,
    tx_base: usize,
    tx_end: usize,
    tx_buf_id: RIO_BUFFERID,
    staging_base: usize,
    staging_end: usize,
    staging_buf_id: RIO_BUFFERID,
    rx_staging_base: usize,
    rx_staging_end: usize,
    rx_staging_buf_id: RIO_BUFFERID,
    pub(crate) recv_pool: RecvPool,
    pub(crate) tx_staging_pool: RecvPool,
    /// Private kernel-only TX staging pool never exposed to user `tx_allocator()`.
    /// Slots are held strictly for in-flight `RIOSend`s, so awaiting a slot here
    /// is guaranteed deadlock-free even if user code holds 100% of `tx_pool`.
    private_staging_pool: RecvPool,
    /// Private kernel-only RX staging pool never exposed to caller `BytesBuf`/`BytesView`s.
    /// Slots are held strictly for in-flight fallback `RIOReceive`s (`read_at_most_into`,
    /// `read_any_impl`, and `RioConcurrentReader::read_next`) and copied into a caller-owned
    /// buffer before returning, so accumulating reads such as `ReadExt::read_exactly` cannot
    /// self-deadlock when the caller holds 100% of `rx_pool`.
    private_rx_staging_pool: RecvPool,
    pub(crate) registry: Arc<SlabRegistry<RIO_BUFFERID>>,
    active_custom_pools: Arc<AtomicUsize>,
    custom_pools: Arc<Mutex<Vec<CustomPoolEntry>>>,
    pub(crate) stats: RioStatsAtomic,
}

struct CustomPoolEntry {
    pool_id: u64,
    base: usize,
    len: usize,
    weak: Weak<RioRegisteredPool>,
}

enum CustomPoolLock {
    NotContained,
    Contended,
    Locked(RIO_BUF, BorrowedLocks),
}

enum CustomPoolLookup {
    NotFound,
    Contended,
    Locked(RIO_BUF, BorrowedLocks, Arc<RioRegisteredPool>),
}

/// Reference-counted Winsock RIO registration for a user-supplied custom [`PinnedSlabPool`].
///
/// Sockets and in-flight [`RioOpState`]s hold `Arc<RioRegisteredPool>`. When the final socket
/// and final in-flight RIO operation referencing this pool drop, `Drop` invokes
/// `RIODeregisterBuffer` before releasing `self.pool`, reclaiming both kernel registration
/// resources and the backing OS-pinned memory without occupying [`SlabRegistry`]'s fixed slots.
pub(crate) struct RioRegisteredPool {
    fns: RioFnTable,
    pool: PinnedSlabPool,
    base: usize,
    len: usize,
    slot_size: usize,
    slot_shift: Option<u32>,
    buf_id: RIO_BUFFERID,
    slot_locks: Box<[AtomicBool]>,
    active_counter: Arc<AtomicUsize>,
    custom_pools: Arc<Mutex<Vec<CustomPoolEntry>>>,
}

impl fmt::Debug for RioRegisteredPool {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RioRegisteredPool")
            .field("pool_id", &self.pool.id())
            .field("buf_id", &self.buf_id)
            .finish_non_exhaustive()
    }
}

impl RioRegisteredPool {
    fn register(
        fns: RioFnTable,
        pool: &PinnedSlabPool,
        active_counter: Arc<AtomicUsize>,
        custom_pools: Arc<Mutex<Vec<CustomPoolEntry>>>,
    ) -> io::Result<Arc<Self>> {
        let register_fn = fns
            .0
            .RIORegisterBuffer
            .ok_or_else(|| io::Error::other("RIORegisterBuffer missing"))?;
        if fns.0.RIODeregisterBuffer.is_none() {
            return Err(io::Error::other("RIODeregisterBuffer missing"));
        }
        let region = pool.region();
        let len_u32 = u32::try_from(region.len()).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
        // SAFETY: `region` is OS-committed pinned memory kept alive by `self.pool` until after
        // `RIODeregisterBuffer` runs in `Drop::drop`.
        let buf_id = unsafe { register_fn(region.base().as_ptr(), len_u32) };
        if buf_id == RIO_INVALID_BUFFERID {
            return Err(io::Error::last_os_error());
        }
        let base = pool.base().as_ptr().addr();
        let len = pool.len();
        let slot_size = pool.slot_size();
        let slot_count = len.div_ceil(slot_size).max(1);
        let slot_locks = (0..slot_count)
            .map(|_| AtomicBool::new(false))
            .collect::<Vec<_>>()
            .into_boxed_slice();
        let slot_shift = slot_size.is_power_of_two().then(|| slot_size.trailing_zeros());
        active_counter.fetch_add(1, Ordering::Release);
        Ok(Arc::new(Self {
            fns,
            pool: pool.clone(),
            base,
            len,
            slot_size,
            slot_shift,
            buf_id,
            slot_locks,
            active_counter,
            custom_pools,
        }))
    }

    #[inline]
    pub(crate) fn buf_id(&self) -> RIO_BUFFERID {
        self.buf_id
    }

    #[inline]
    fn slot_for_offset(&self, offset: usize) -> usize {
        match self.slot_shift {
            Some(shift) => offset >> shift,
            None => offset / self.slot_size,
        }
    }

    #[inline]
    fn match_slice(&self, ptr: *const u8, len: usize) -> Option<(usize, usize, usize)> {
        let delta = ptr.addr().wrapping_sub(self.base);
        if delta < self.len && len <= self.len - delta {
            let first_slot = self.slot_for_offset(delta);
            let last_byte = if len == 0 { delta } else { delta + len - 1 };
            let last_slot = self.slot_for_offset(last_byte);
            return Some((delta, first_slot, last_slot));
        }
        None
    }

    #[inline]
    fn rio_buf_for_slice(&self, ptr: *const u8, len: usize) -> Option<RIO_BUF> {
        let (offset, _, _) = self.match_slice(ptr, len)?;
        Some(RIO_BUF {
            BufferId: self.buf_id,
            Offset: u32::try_from(offset).expect("custom slab offset fits u32"),
            Length: u32::try_from(len).expect("custom slab len fits u32"),
        })
    }

    /// Attempts to exclusively lock the slots covering `[ptr .. ptr + len)`.
    ///
    /// # Safety
    ///
    /// The caller must retain an `Arc<RioRegisteredPool>` covering this `self` until after the
    /// returned [`BorrowedLocks`] has dropped.
    #[inline]
    unsafe fn try_lock_slice(&self, ptr: *const u8, len: usize) -> CustomPoolLock {
        let Some((offset, first_slot, last_slot)) = self.match_slice(ptr, len) else {
            return CustomPoolLock::NotContained;
        };
        // SAFETY: Caller guarantees `Arc<RioRegisteredPool>` outlives the returned `BorrowedLocks`.
        if let Some(locks) = unsafe { BorrowedLocks::try_lock_slice(&self.slot_locks, first_slot, last_slot) } {
            let rio_buf = RIO_BUF {
                BufferId: self.buf_id,
                Offset: u32::try_from(offset).expect("custom slab offset fits u32"),
                Length: u32::try_from(len).expect("custom slab len fits u32"),
            };
            CustomPoolLock::Locked(rio_buf, locks)
        } else {
            CustomPoolLock::Contended
        }
    }
}

impl Drop for RioRegisteredPool {
    fn drop(&mut self) {
        if let Some(deregister_fn) = self.fns.0.RIODeregisterBuffer {
            // SAFETY: Final strong reference dropped; zero sockets or in-flight RIO operations
            // reference `self.buf_id`, and `self.pool` stays mapped until after `Drop::drop`.
            unsafe {
                deregister_fn(self.buf_id);
            }
        }
        self.active_counter.fetch_sub(1, Ordering::AcqRel);
        if let Some(mut entries) = self.custom_pools.try_lock() {
            entries.retain(|entry| entry.weak.strong_count() > 0);
        }
    }
}

/// Prepared Winsock RIO buffer descriptor together with its lifetime guards.
///
/// Field declaration order enforces the drop invariant: `locks` unlocks slot locks BEFORE
/// `guard` returns slab memory and BEFORE `extra` drops any custom `Arc<RioRegisteredPool>`.
pub(crate) struct PreparedRioOp {
    pub(crate) rio_buf: RIO_BUF,
    pub(crate) locks: BorrowedLocks,
    pub(crate) guard: MemoryGuard,
    pub(crate) extra: RioExtraGuard,
}

impl std::fmt::Debug for RioEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RioEngine").finish_non_exhaustive()
    }
}

fn register_region_with_fns(fns: &RioFnTable, region: &PinnedRegion) -> io::Result<RIO_BUFFERID> {
    let register_fn = fns
        .0
        .RIORegisterBuffer
        .ok_or_else(|| io::Error::other("RIORegisterBuffer missing"))?;
    let deregister_fn = fns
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

impl RioEngine {
    fn new(
        port: PortHandle,
        submit_state: Arc<AtomicUsize>,
        rx_pool: &PinnedSlabPool,
        tx_pool: &PinnedSlabPool,
        recv_pool: RecvPool,
    ) -> io::Result<Arc<Self>> {
        let fns = load_rio_table()?;
        let rx_buf_id = register_region_with_fns(&fns, rx_pool.region())?;
        let tx_buf_id = register_region_with_fns(&fns, tx_pool.region())?;
        let staging_slots = tx_pool.slot_count().clamp(1, 16);
        let staging_slab = PinnedSlabPool::new(tx_pool.slot_size(), staging_slots)?;
        let staging_buf_id = register_region_with_fns(&fns, staging_slab.region())?;
        let rx_staging_slots = rx_pool.slot_count().clamp(1, 16);
        let rx_staging_slab = PinnedSlabPool::new(rx_pool.slot_size(), rx_staging_slots)?;
        let rx_staging_buf_id = register_region_with_fns(&fns, rx_staging_slab.region())?;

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

        let registry = Arc::new(SlabRegistry::<RIO_BUFFERID>::new());
        let _ = registry
            .register_pool(rx_pool, rx_buf_id)
            .ok_or_else(|| io::Error::other("RIO SlabRegistry full"))?;
        let _ = registry
            .register_pool(tx_pool, tx_buf_id)
            .ok_or_else(|| io::Error::other("RIO SlabRegistry full"))?;
        let _ = registry
            .register_pool(&staging_slab, staging_buf_id)
            .ok_or_else(|| io::Error::other("RIO SlabRegistry full"))?;
        let _ = registry
            .register_pool(&rx_staging_slab, rx_staging_buf_id)
            .ok_or_else(|| io::Error::other("RIO SlabRegistry full"))?;

        let rx_base = rx_pool.base().as_ptr().addr();
        let rx_end = rx_base + rx_pool.region().len();
        let tx_base = tx_pool.base().as_ptr().addr();
        let tx_end = tx_base + tx_pool.region().len();
        let staging_base = staging_slab.base().as_ptr().addr();
        let staging_end = staging_base + staging_slab.region().len();
        let rx_staging_base = rx_staging_slab.base().as_ptr().addr();
        let rx_staging_end = rx_staging_base + rx_staging_slab.region().len();
        let tx_staging_pool = RecvPool::new(tx_pool.clone());
        let private_staging_pool = RecvPool::new(staging_slab);
        let private_rx_staging_pool = RecvPool::new(rx_staging_slab);
        Ok(Arc::new(Self {
            fns,
            cq_lock: Mutex::new(CqState {
                cq,
                _notify_overlapped: PinnedOverlapped(notify_overlapped),
            }),
            notify_armed: AtomicBool::new(false),
            submit_state,
            rx_pool: rx_pool.clone(),
            tx_pool: tx_pool.clone(),
            rx_base,
            rx_end,
            rx_buf_id,
            tx_base,
            tx_end,
            tx_buf_id,
            staging_base,
            staging_end,
            staging_buf_id,
            rx_staging_base,
            rx_staging_end,
            rx_staging_buf_id,
            recv_pool,
            tx_staging_pool,
            private_staging_pool,
            private_rx_staging_pool,
            registry,
            active_custom_pools: Arc::new(AtomicUsize::new(0)),
            custom_pools: Arc::new(Mutex::new(Vec::new())),
            stats: RioStatsAtomic::default(),
        }))
    }

    #[inline]
    pub(crate) fn tx_allocator(&self) -> bytesbuf::alloc::BufferAllocator {
        let block_size = std::num::NonZeroUsize::new(self.tx_pool.slot_size()).expect("slot_size is nonzero");
        bytesbuf::alloc::BufferAllocator::with_preferred_block_size(self.tx_pool.clone(), block_size)
    }

    #[inline]
    pub(crate) fn max_send_slot_size(&self) -> usize {
        self.tx_pool.slot_size().min(self.rx_pool.slot_size())
    }

    #[inline]
    fn builtin_pool_buf_id(&self, pool: &PinnedSlabPool) -> Option<RIO_BUFFERID> {
        let id = pool.id();
        if id == self.rx_pool.id() {
            Some(self.rx_buf_id)
        } else if id == self.tx_pool.id() {
            Some(self.tx_buf_id)
        } else if id == self.private_staging_pool.pool().id() {
            Some(self.staging_buf_id)
        } else if id == self.private_rx_staging_pool.pool().id() {
            Some(self.rx_staging_buf_id)
        } else {
            None
        }
    }

    /// Acquires a RIO buffer registration for `pool`.
    ///
    /// Built-in worker pools return `(buf_id, None)` directly. User-supplied custom pools return
    /// `(buf_id, Some(Arc<RioRegisteredPool>))` deduplicated across active sockets on this worker;
    /// once the final socket and final in-flight RIO op drop their `Arc`, the buffer is
    /// automatically unregistered via `RIODeregisterBuffer` and the backing pool released.
    pub(crate) fn acquire_pool_registration(&self, pool: &PinnedSlabPool) -> io::Result<(RIO_BUFFERID, Option<Arc<RioRegisteredPool>>)> {
        if let Some(buf_id) = self.builtin_pool_buf_id(pool) {
            return Ok((buf_id, None));
        }
        let pool_id = pool.id();
        let mut entries = self.custom_pools.lock();
        entries.retain(|entry| entry.weak.strong_count() > 0);
        for entry in entries.iter() {
            if entry.pool_id == pool_id
                && let Some(existing) = entry.weak.upgrade()
            {
                return Ok((existing.buf_id(), Some(existing)));
            }
        }
        let reg = RioRegisteredPool::register(
            self.fns,
            pool,
            Arc::clone(&self.active_custom_pools),
            Arc::clone(&self.custom_pools),
        )?;
        let buf_id = reg.buf_id();
        entries.push(CustomPoolEntry {
            pool_id,
            base: reg.base,
            len: reg.len,
            weak: Arc::downgrade(&reg),
        });
        Ok((buf_id, Some(reg)))
    }

    fn try_lock_active_custom_pool(&self, ptr: *const u8, len: usize) -> CustomPoolLookup {
        if self.active_custom_pools.load(Ordering::Acquire) == 0 {
            return CustomPoolLookup::NotFound;
        }
        let addr = ptr.addr();
        let candidate = {
            let mut entries = self.custom_pools.lock();
            entries.retain(|entry| entry.weak.strong_count() > 0);
            let mut found = None;
            for entry in entries.iter() {
                let delta = addr.wrapping_sub(entry.base);
                if delta < entry.len
                    && len <= entry.len - delta
                    && let Some(reg) = entry.weak.upgrade()
                {
                    found = Some(reg);
                    break;
                }
            }
            found
        };
        let Some(reg) = candidate else {
            return CustomPoolLookup::NotFound;
        };
        // SAFETY: `reg` (`Arc<RioRegisteredPool>`) is returned alongside `locks` and kept alive
        // inside `PreparedRioOp::extra` / `RioOpState::extra` until after `locks` drops.
        match unsafe { reg.try_lock_slice(ptr, len) } {
            CustomPoolLock::Locked(rio_buf, locks) => CustomPoolLookup::Locked(rio_buf, locks, reg),
            CustomPoolLock::Contended => CustomPoolLookup::Contended,
            CustomPoolLock::NotContained => CustomPoolLookup::NotFound,
        }
    }

    #[inline]
    pub(crate) fn cq_handle(&self) -> RIO_CQ {
        self.cq_lock.lock().cq
    }

    pub(crate) fn register_region(&self, region: &PinnedRegion) -> io::Result<RIO_BUFFERID> {
        register_region_with_fns(&self.fns, region)
    }

    /// Direct O(1) `RIO_BUF` construction for a freshly popped receive or RX staging slot,
    /// returning the [`RioExtraGuard`] needed to keep any custom [`RioRegisteredPool`] registered
    /// across the in-flight operation.
    #[inline]
    pub(crate) fn rio_buf_for_rx_slot(
        &self,
        ptr: *const u8,
        len: usize,
        custom_reg: Option<&Arc<RioRegisteredPool>>,
    ) -> io::Result<(RIO_BUF, RioExtraGuard)> {
        if let Some(reg) = custom_reg
            && let Some(rio_buf) = reg.rio_buf_for_slice(ptr, len)
        {
            return Ok((
                rio_buf,
                RioExtraGuard::Pool {
                    reg: Some(Arc::clone(reg)),
                },
            ));
        }
        let addr = ptr.addr();
        if addr >= self.rx_base && addr.checked_add(len).is_some_and(|end| end <= self.rx_end) {
            return Ok((
                RIO_BUF {
                    BufferId: self.rx_buf_id,
                    Offset: u32::try_from(addr - self.rx_base).expect("slab offset fits u32"),
                    Length: u32::try_from(len).expect("recv len fits u32"),
                },
                RioExtraGuard::None,
            ));
        }
        if addr >= self.rx_staging_base && addr.checked_add(len).is_some_and(|end| end <= self.rx_staging_end) {
            return Ok((
                RIO_BUF {
                    BufferId: self.rx_staging_buf_id,
                    Offset: u32::try_from(addr - self.rx_staging_base).expect("rx staging offset fits u32"),
                    Length: u32::try_from(len).expect("rx staging len fits u32"),
                },
                RioExtraGuard::None,
            ));
        }
        let m = self
            .registry
            .lookup(ptr, len)
            .ok_or_else(|| io::Error::other("fresh RecvPool slot missing from RIO registry"))?;
        Ok((
            RIO_BUF {
                BufferId: m.meta,
                Offset: u32::try_from(m.offset).expect("slab offset fits u32"),
                Length: u32::try_from(len).expect("recv len fits u32"),
            },
            RioExtraGuard::None,
        ))
    }

    #[inline]
    pub(crate) fn try_acquire_rx_staging_buf_with_origin(&self, recv_pool: &RecvPool) -> Option<(BytesBuf, bool)> {
        if let Some(buf) = recv_pool.try_acquire_buf() {
            return Some((buf, false));
        }
        self.private_rx_staging_pool.try_acquire_buf().map(|buf| (buf, true))
    }

    pub(crate) async fn acquire_rx_staging_buf_with_origin_async(&self, recv_pool: &RecvPool) -> (BytesBuf, bool) {
        if let Some(item) = self.try_acquire_rx_staging_buf_with_origin(recv_pool) {
            return item;
        }
        // Wake as soon as either `recv_pool` or the kernel-only `private_rx_staging_pool`
        // frees a slot; because `private_rx_staging_pool` is never exposed to callers,
        // user-held `rx_pool` slots (e.g. inside `ReadExt::read_exactly`) cannot self-deadlock.
        std::future::poll_fn(|cx| {
            if let Some(item) = self.try_acquire_rx_staging_buf_with_origin(recv_pool) {
                return std::task::Poll::Ready(item);
            }
            recv_pool.pool().register_waiter(cx.waker());
            self.private_rx_staging_pool.pool().register_waiter(cx.waker());
            if let Some(item) = self.try_acquire_rx_staging_buf_with_origin(recv_pool) {
                return std::task::Poll::Ready(item);
            }
            std::task::Poll::Pending
        })
        .await
    }

    pub(crate) async fn acquire_rx_staging_buf_async(&self, recv_pool: &RecvPool) -> BytesBuf {
        self.acquire_rx_staging_buf_with_origin_async(recv_pool).await.0
    }

    #[cfg(test)]
    pub(crate) fn new_stub_for_test(fns: RioFnTable, slot_size: usize, rx_slots: usize, rx_staging_slots: usize) -> io::Result<Arc<Self>> {
        let rx_pool = PinnedSlabPool::new(slot_size, rx_slots)?;
        let tx_pool = PinnedSlabPool::new(slot_size, 1)?;
        let staging_slab = PinnedSlabPool::new(slot_size, 1)?;
        let rx_staging_slab = PinnedSlabPool::new(slot_size, rx_staging_slots)?;
        let rx_buf_id: RIO_BUFFERID = 1;
        let tx_buf_id: RIO_BUFFERID = 2;
        let staging_buf_id: RIO_BUFFERID = 3;
        let rx_staging_buf_id: RIO_BUFFERID = 4;

        let registry = Arc::new(SlabRegistry::<RIO_BUFFERID>::new());
        let _ = registry.register_pool(&rx_pool, rx_buf_id);
        let _ = registry.register_pool(&tx_pool, tx_buf_id);
        let _ = registry.register_pool(&staging_slab, staging_buf_id);
        let _ = registry.register_pool(&rx_staging_slab, rx_staging_buf_id);

        let rx_base = rx_pool.base().as_ptr().addr();
        let rx_end = rx_base + rx_pool.region().len();
        let tx_base = tx_pool.base().as_ptr().addr();
        let tx_end = tx_base + tx_pool.region().len();
        let staging_base = staging_slab.base().as_ptr().addr();
        let staging_end = staging_base + staging_slab.region().len();
        let rx_staging_base = rx_staging_slab.base().as_ptr().addr();
        let rx_staging_end = rx_staging_base + rx_staging_slab.region().len();
        // SAFETY: `OVERLAPPED` is valid when zeroed; stub engine never arms IOCP notifications.
        let notify_overlapped = Box::pin(unsafe { std::mem::zeroed::<OVERLAPPED>() });
        let recv_pool = RecvPool::new(rx_pool.clone());
        let tx_staging_pool = RecvPool::new(tx_pool.clone());
        let private_staging_pool = RecvPool::new(staging_slab);
        let private_rx_staging_pool = RecvPool::new(rx_staging_slab);

        Ok(Arc::new(Self {
            fns,
            cq_lock: Mutex::new(CqState {
                cq: RIO_INVALID_CQ,
                _notify_overlapped: PinnedOverlapped(notify_overlapped),
            }),
            notify_armed: AtomicBool::new(false),
            submit_state: Arc::new(AtomicUsize::new(0)),
            rx_pool,
            tx_pool,
            rx_base,
            rx_end,
            rx_buf_id,
            tx_base,
            tx_end,
            tx_buf_id,
            staging_base,
            staging_end,
            staging_buf_id,
            rx_staging_base,
            rx_staging_end,
            rx_staging_buf_id,
            recv_pool,
            tx_staging_pool,
            private_staging_pool,
            private_rx_staging_pool,
            registry,
            active_custom_pools: Arc::new(AtomicUsize::new(0)),
            custom_pools: Arc::new(Mutex::new(Vec::new())),
            stats: RioStatsAtomic::default(),
        }))
    }

    #[cfg(test)]
    pub(crate) fn active_custom_pool_count(&self) -> usize {
        self.active_custom_pools.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(crate) fn custom_pool_table_len(&self) -> usize {
        self.custom_pools.lock().len()
    }

    #[cfg(test)]
    pub(crate) fn private_rx_staging_pool(&self) -> &RecvPool {
        &self.private_rx_staging_pool
    }

    #[cfg(test)]
    pub(crate) fn test_rx_buf_ids(&self) -> (RIO_BUFFERID, RIO_BUFFERID) {
        (self.rx_buf_id, self.rx_staging_buf_id)
    }

    #[cfg(test)]
    pub(crate) fn test_rx_region_ptr(&self, buf_id: RIO_BUFFERID, offset: usize) -> *mut u8 {
        if buf_id == self.rx_buf_id {
            // SAFETY: Test offset stays within `self.rx_pool`'s committed region.
            return unsafe { self.rx_pool.base().as_ptr().add(offset) };
        }
        if buf_id == self.rx_staging_buf_id {
            // SAFETY: Test offset stays within `self.private_rx_staging_pool`'s committed region.
            return unsafe { self.private_rx_staging_pool.pool().base().as_ptr().add(offset) };
        }
        let entries = self.custom_pools.lock();
        for entry in entries.iter() {
            if let Some(reg) = entry.weak.upgrade()
                && reg.buf_id == buf_id
            {
                // SAFETY: Test offset stays within `reg.pool`'s committed region.
                return unsafe { reg.pool.base().as_ptr().add(offset) };
            }
        }
        panic!("unknown test RIO_BUFFERID: {buf_id:?}");
    }

    /// Direct O(1) `RIO_BUF` construction for a freshly popped slot from either
    /// `tx_staging_pool` or `private_staging_pool`.
    #[inline]
    pub(crate) fn rio_buf_for_tx_staging(&self, addr: usize, len: usize) -> RIO_BUF {
        if addr >= self.tx_base && addr + len <= self.tx_end {
            RIO_BUF {
                BufferId: self.tx_buf_id,
                Offset: u32::try_from(addr - self.tx_base).expect("tx staging offset fits u32"),
                Length: u32::try_from(len).expect("tx staging len fits u32"),
            }
        } else {
            debug_assert!(addr >= self.staging_base && addr + len <= self.staging_end);
            RIO_BUF {
                BufferId: self.staging_buf_id,
                Offset: u32::try_from(addr - self.staging_base).expect("private staging offset fits u32"),
                Length: u32::try_from(len).expect("private staging len fits u32"),
            }
        }
    }

    #[inline]
    pub(crate) fn try_acquire_tx_staging_buf(&self) -> Option<BytesBuf> {
        self.tx_staging_pool
            .try_acquire_buf()
            .or_else(|| self.private_staging_pool.try_acquire_buf())
    }

    pub(crate) async fn acquire_tx_staging_buf_async(&self) -> BytesBuf {
        if let Some(buf) = self.try_acquire_tx_staging_buf() {
            return buf;
        }
        // Only await the private kernel-only staging pool so user-held `tx_pool` slots
        // can never deadlock an outgoing shadow-copied send.
        self.private_staging_pool.acquire_buf_async().await
    }

    #[inline]
    pub(crate) fn try_prepare_zero_copy_send(&self, view: &BytesView, slice: &[u8]) -> Option<PreparedRioOp> {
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
                return Some(PreparedRioOp {
                    rio_buf,
                    locks,
                    guard: view.extend_lifetime(),
                    extra: RioExtraGuard::None,
                });
            }
            self.stats.lock_contention_shadow_copies.fetch_add(1, Ordering::Relaxed);
            return None;
        }
        match self.try_lock_active_custom_pool(slice.as_ptr(), slice.len()) {
            CustomPoolLookup::Locked(rio_buf, locks, reg) => {
                self.stats.zero_copy_sends.fetch_add(1, Ordering::Relaxed);
                Some(PreparedRioOp {
                    rio_buf,
                    locks,
                    guard: view.extend_lifetime(),
                    extra: RioExtraGuard::Pool { reg: Some(reg) },
                })
            }
            CustomPoolLookup::Contended => {
                self.stats.lock_contention_shadow_copies.fetch_add(1, Ordering::Relaxed);
                None
            }
            CustomPoolLookup::NotFound => None,
        }
    }

    #[inline]
    pub(crate) fn stage_slice_in_tx_buf(&self, mut copy_buf: BytesBuf, slice: &[u8]) -> PreparedRioOp {
        self.stats.shadow_copy_sends.fetch_add(1, Ordering::Relaxed);
        let dst = copy_buf.first_unfilled_slice();
        let copy_len = slice.len().min(dst.len());
        let dst_ptr = dst.as_mut_ptr().cast::<u8>();
        // SAFETY: `slice` and `dst_ptr` are disjoint live buffers of at least `copy_len` bytes.
        unsafe {
            ptr::copy_nonoverlapping(slice.as_ptr(), dst_ptr, copy_len);
        }
        let rio_buf = self.rio_buf_for_tx_staging(dst_ptr.addr(), copy_len);
        // This slot was just popped exclusively from our staging pool and never exposed outside this op,
        // so `BorrowedLocks::Empty` is sound without taking an extra atomic slot lock.
        let guard = copy_buf.extend_lifetime();
        PreparedRioOp {
            rio_buf,
            locks: BorrowedLocks::Empty,
            guard,
            extra: RioExtraGuard::None,
        }
    }

    pub(crate) async fn prepare_send_slice_async(&self, view: &BytesView, slice: &[u8]) -> PreparedRioOp {
        if let Some(zc) = self.try_prepare_zero_copy_send(view, slice) {
            return zc;
        }
        let copy_buf = self.acquire_tx_staging_buf_async().await;
        self.stage_slice_in_tx_buf(copy_buf, slice)
    }

    pub(crate) fn prepare_recv_buf<A: std::alloc::Allocator + Clone + Send + 'static>(
        &self,
        buf: &mut BytesBuf<A>,
        max_len: usize,
        recv_pool: &PinnedSlabPool,
        custom_reg: Option<&Arc<RioRegisteredPool>>,
    ) -> Option<PreparedRioOp> {
        let want = max_len.min(recv_pool.slot_size());
        if buf.remaining_capacity() == 0 {
            buf.reserve_in(want, recv_pool);
        }
        let (ptr, cap) = {
            let unfilled = buf.first_unfilled_slice();
            (unfilled.as_ptr().cast::<u8>(), unfilled.len().min(want))
        };
        if let Some(reg) = custom_reg {
            // SAFETY: `Arc::clone(reg)` is stored in `PreparedRioOp::extra` and dropped after `locks`.
            match unsafe { reg.try_lock_slice(ptr, cap) } {
                CustomPoolLock::Locked(rio_buf, locks) => {
                    return Some(PreparedRioOp {
                        rio_buf,
                        locks,
                        guard: buf.extend_lifetime(),
                        extra: RioExtraGuard::Pool {
                            reg: Some(Arc::clone(reg)),
                        },
                    });
                }
                CustomPoolLock::Contended => return None,
                CustomPoolLock::NotContained => {}
            }
        }
        if let Some(m) = self.registry.lookup(ptr, cap) {
            // SAFETY: `self.registry` outlives every RIO op.
            if let Some(locks) = unsafe { self.registry.try_lock_borrowed(m) } {
                let rio_buf = RIO_BUF {
                    BufferId: m.meta,
                    Offset: u32::try_from(m.offset).expect("slab offset fits u32"),
                    Length: u32::try_from(cap).expect("recv len fits u32"),
                };
                return Some(PreparedRioOp {
                    rio_buf,
                    locks,
                    guard: buf.extend_lifetime(),
                    extra: RioExtraGuard::None,
                });
            }
            return None;
        }
        if let CustomPoolLookup::Locked(rio_buf, locks, reg) = self.try_lock_active_custom_pool(ptr, cap) {
            return Some(PreparedRioOp {
                rio_buf,
                locks,
                guard: buf.extend_lifetime(),
                extra: RioExtraGuard::Pool { reg: Some(reg) },
            });
        }
        None
    }

    /// Non-blocking user-space `RIODequeueCompletion` drain without touching `RIONotify`.
    pub(crate) fn try_dequeue_ready(&self) -> io::Result<bool> {
        let mut results: [MaybeUninit<RIORESULT>; 256] = [const { MaybeUninit::uninit() }; 256];
        let mut any = false;
        loop {
            let dequeued = {
                let Some(guard) = self.cq_lock.try_lock() else {
                    return Ok(any);
                };
                let dequeue_fn = self
                    .fns
                    .0
                    .RIODequeueCompletion
                    .ok_or_else(|| io::Error::other("RIODequeueCompletion missing"))?;
                // SAFETY: Single-consumer CQ serialized by `cq_lock`; kernel initializes `dequeued` entries.
                unsafe { dequeue_fn(guard.cq, results.as_mut_ptr().cast::<RIORESULT>(), 256) }
            };
            if dequeued == u32::MAX {
                return Err(io::Error::other("RIODequeueCompletion returned RIO_CORRUPT_CQ"));
            }
            if dequeued > 0 {
                any = true;
                // SAFETY: `RIODequeueCompletion` initialized the first `dequeued` elements.
                let slice = unsafe { std::slice::from_raw_parts(results.as_ptr().cast::<RIORESULT>(), dequeued as usize) };
                self.dispatch_rio_results(slice);
            }
            if dequeued < 256 {
                break;
            }
        }
        Ok(any)
    }

    #[inline]
    pub(crate) fn try_begin_op(&self) -> io::Result<()> {
        try_begin_op_atomic(&self.submit_state)
    }

    #[inline]
    pub(crate) fn end_op(&self) {
        end_op_atomic(&self.submit_state);
    }

    fn dispatch_rio_results(&self, results: &[RIORESULT]) {
        for r in results {
            if r.RequestContext != 0 {
                let ctx_addr = usize::try_from(r.RequestContext).expect("64-bit pointer fits usize");
                let op_ptr: *mut RioOpState = ptr::with_exposed_provenance_mut(ctx_addr);
                // SAFETY: Every RIO op passed a live pooled `NonNull<RioOpState>` holding one kernel ref.
                let op = unsafe { NonNull::new_unchecked(op_ptr) };
                let res = if r.Status == 0 {
                    Ok(r.BytesTransferred)
                } else {
                    Err(io::Error::from_raw_os_error(r.Status))
                };
                // SAFETY: Kernel ref keeps `op` valid through `complete`.
                let op_ref = unsafe { &*op.as_ptr() };
                op_ref.complete(res);
                self.end_op();
                // SAFETY: Releasing kernel ref immediately after completion.
                unsafe {
                    RioOpState::release(op);
                }
            }
        }
    }

    /// Drains ready user-space completions before sleeping; arms `RIONotify` only if empty.
    ///
    /// Returns `Ok(true)` if completions were already available (caller should not block in IOCP).
    pub(crate) fn drain_or_arm_notify(&self) -> io::Result<bool> {
        let mut results: [MaybeUninit<RIORESULT>; 256] = [const { MaybeUninit::uninit() }; 256];
        let mut any = false;
        loop {
            let dequeued = {
                let guard = self.cq_lock.lock();
                let dequeue_fn = self
                    .fns
                    .0
                    .RIODequeueCompletion
                    .ok_or_else(|| io::Error::other("RIODequeueCompletion missing"))?;
                // SAFETY: Single-consumer CQ serialized by `cq_lock`; kernel initializes `n` entries.
                let n = unsafe { dequeue_fn(guard.cq, results.as_mut_ptr().cast::<RIORESULT>(), 256) };
                if n == 0 && !any && !self.notify_armed.load(Ordering::Acquire) {
                    let notify_fn = self.fns.0.RIONotify.ok_or_else(|| io::Error::other("RIONotify missing"))?;
                    // SAFETY: `notify_armed` is false and CQ was observed empty under `cq_lock`.
                    let notify_rc = unsafe { notify_fn(guard.cq) };
                    if notify_rc != 0 {
                        return Err(io::Error::from_raw_os_error(notify_rc));
                    }
                    self.notify_armed.store(true, Ordering::Release);
                }
                n
            };
            if dequeued == u32::MAX {
                return Err(io::Error::other("RIODequeueCompletion returned RIO_CORRUPT_CQ"));
            }
            if dequeued > 0 {
                any = true;
                // SAFETY: `RIODequeueCompletion` initialized the first `dequeued` elements.
                let slice = unsafe { std::slice::from_raw_parts(results.as_ptr().cast::<RIORESULT>(), dequeued as usize) };
                self.dispatch_rio_results(slice);
            }
            if dequeued < 256 {
                break;
            }
        }
        Ok(any)
    }

    /// Drains ready completions after an IOCP `RIO_CQ_KEY` wakeup without re-arming `RIONotify`.
    ///
    /// Deferring `RIONotify` until `drain_or_arm_notify` (when the worker actually goes to sleep)
    /// eliminates kernel `RIONotify` + IOCP interrupt storms during sustained load.
    fn drain_rio_cq(&self) -> io::Result<bool> {
        let mut results: [MaybeUninit<RIORESULT>; 256] = [const { MaybeUninit::uninit() }; 256];
        let mut any = false;
        let mut cleared_notify = false;
        loop {
            let dequeued = {
                let guard = self.cq_lock.lock();
                if !cleared_notify {
                    self.notify_armed.store(false, Ordering::Release);
                    cleared_notify = true;
                }
                let dequeue_fn = self
                    .fns
                    .0
                    .RIODequeueCompletion
                    .ok_or_else(|| io::Error::other("RIODequeueCompletion missing"))?;
                // SAFETY: Single-consumer CQ serialized by `cq_lock`; kernel initializes `n` entries.
                unsafe { dequeue_fn(guard.cq, results.as_mut_ptr().cast::<RIORESULT>(), 256) }
            };
            if dequeued == u32::MAX {
                return Err(io::Error::other("RIODequeueCompletion returned RIO_CORRUPT_CQ"));
            }
            if dequeued > 0 {
                any = true;
                // SAFETY: `RIODequeueCompletion` initialized the first `dequeued` elements.
                let slice = unsafe { std::slice::from_raw_parts(results.as_ptr().cast::<RIORESULT>(), dequeued as usize) };
                self.dispatch_rio_results(slice);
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
/// Holds the single worker IOCP port, separate kernel RX and application TX
/// `PinnedSlabPool`s, `RecvPool` (backed by `rx_pool`), and lazily initialized
/// Winsock RIO + Windows 11 `IoRing` v3 sub-engines.
pub(crate) struct WinShared {
    pub(crate) config: IoConfig,
    pub(crate) port: PortHandle,
    /// Per-driver submission gate and active IOCP/RIO in-flight counter.
    /// High bit (`SUBMIT_CLOSED_BIT`) marks shutdown; lower bits count active ops on this driver.
    pub(crate) submit_state: Arc<AtomicUsize>,
    secondary_failed: AtomicBool,
    secondary_error: Mutex<Option<io::Error>>,
    pub(crate) rx_pool: PinnedSlabPool,
    pub(crate) tx_pool: PinnedSlabPool,
    pub(crate) recv_pool: RecvPool,
    rio: OnceLock<Result<Arc<RioEngine>, String>>,
    ioring: OnceLock<Result<Arc<ioring::IoRingEngine>, String>>,
}

impl std::fmt::Debug for WinShared {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WinShared")
            .field("config", &self.config)
            .field("closed", &self.is_closed())
            .finish_non_exhaustive()
    }
}

impl WinShared {
    #[inline]
    pub(crate) fn is_closed(&self) -> bool {
        (self.submit_state.load(Ordering::Acquire) & SUBMIT_CLOSED_BIT) != 0
    }

    #[inline]
    pub(crate) fn active_ops(&self) -> usize {
        self.submit_state.load(Ordering::Acquire) & !SUBMIT_CLOSED_BIT
    }

    #[inline]
    pub(crate) fn try_begin_op(&self) -> io::Result<()> {
        try_begin_op_atomic(&self.submit_state)
    }

    #[inline]
    pub(crate) fn end_op(&self) {
        end_op_atomic(&self.submit_state);
    }

    fn record_secondary_error(&self, err: io::Error) {
        self.submit_state.fetch_or(SUBMIT_CLOSED_BIT, Ordering::AcqRel);
        if let Some(Ok(ioring)) = self.ioring.get() {
            ioring.shutdown();
        }
        let mut slot = self.secondary_error.lock();
        if slot.is_none() {
            *slot = Some(err);
        }
        self.secondary_failed.store(true, Ordering::Release);
    }

    fn take_secondary_error(&self) -> Option<io::Error> {
        if !self.secondary_failed.load(Ordering::Acquire) {
            return None;
        }
        Some(
            self.secondary_error
                .lock()
                .take()
                .unwrap_or_else(|| io::Error::new(io::ErrorKind::BrokenPipe, "Windows secondary I/O driver failed")),
        )
    }

    #[inline]
    pub(crate) fn tx_allocator(&self) -> bytesbuf::alloc::BufferAllocator {
        let block_size = std::num::NonZeroUsize::new(self.tx_pool.slot_size()).expect("slot_size is nonzero");
        bytesbuf::alloc::BufferAllocator::with_preferred_block_size(self.tx_pool.clone(), block_size)
    }

    pub(crate) fn associate(&self, handle: HANDLE) -> io::Result<()> {
        if self.is_closed() {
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
        let res = self.rio.get_or_init(|| {
            RioEngine::new(
                self.port,
                Arc::clone(&self.submit_state),
                &self.rx_pool,
                &self.tx_pool,
                self.recv_pool.clone(),
            )
            .map_err(|e| e.to_string())
        });
        match res {
            Ok(engine) => Ok(Arc::clone(engine)),
            Err(msg) => Err(io::Error::new(io::ErrorKind::Unsupported, msg.clone())),
        }
    }

    pub(crate) fn ioring(&self) -> io::Result<Arc<ioring::IoRingEngine>> {
        let res = self.ioring.get_or_init(|| {
            ioring::IoRingEngine::new(self.port, self.rx_pool.clone(), self.tx_pool.clone())
                .map(Arc::new)
                .map_err(|e| e.to_string())
        });
        match res {
            Ok(engine) => Ok(Arc::clone(engine)),
            Err(msg) => Err(io::Error::new(io::ErrorKind::Unsupported, msg.clone())),
        }
    }

    #[cfg(test)]
    pub(crate) fn rio_stats(&self) -> (u64, u64, u64) {
        match self.rio.get() {
            Some(Ok(engine)) => (
                engine.stats.zero_copy_sends.load(Ordering::Relaxed),
                engine.stats.shadow_copy_sends.load(Ordering::Relaxed),
                engine.stats.lock_contention_shadow_copies.load(Ordering::Relaxed),
            ),
            _ => (0, 0, 0),
        }
    }

    pub(crate) fn resolved_net_backend(&self) -> NetBackend {
        match self.config.net {
            NetBackend::Auto | NetBackend::Iocp => NetBackend::Iocp,
            NetBackend::Rio => NetBackend::Rio,
            NetBackend::Readiness => NetBackend::Readiness,
        }
    }

    pub(crate) fn resolved_net_backend_for_addr(&self, addr: SocketAddr) -> NetBackend {
        if self.config.net == NetBackend::Auto && addr.is_ipv6() {
            return NetBackend::Readiness;
        }
        self.resolved_net_backend()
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
        let rx_pool = PinnedSlabPool::new(self.config.rx_slot_size, self.config.rx_slot_count).map_err(DriverError::from_source)?;
        let tx_pool = PinnedSlabPool::new(self.config.tx_slot_size, self.config.tx_slot_count).map_err(DriverError::from_source)?;
        let recv_pool = RecvPool::new(rx_pool.clone());
        // SAFETY: Creating one unified IOCP handle per Arty worker after all fallible pool setup succeeds.
        let raw = unsafe { CreateIoCompletionPort(INVALID_HANDLE_VALUE, ptr::null_mut(), 0, 0) };
        if raw.is_null() {
            return Err(DriverError::from_source(io::Error::last_os_error()));
        }
        let shared = Arc::new(WinShared {
            config: self.config,
            port: PortHandle(raw.expose_provenance()),
            submit_state: Arc::new(AtomicUsize::new(0)),
            secondary_failed: AtomicBool::new(false),
            secondary_error: Mutex::new(None),
            rx_pool,
            tx_pool,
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

pub(crate) fn configure_windows(cx: &arty::task::Context, config: IoConfig) -> io::Result<()> {
    // If user explicitly configured `NetBackend::Readiness`, initialize `MioContext` first so
    // `arty_mio` claims `DriverRole::Primary` for zero-hop readiness polling!
    if config.net == NetBackend::Readiness {
        let _ = crate::arch::mio_readiness::mio_context(cx)?;
    }
    let ran = Arc::new(AtomicBool::new(false));
    let ran_bg = Arc::clone(&ran);
    let _handle = cx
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
    Ok(())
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
        if !self.shared.is_closed() {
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
            if let Some(err) = self.shared.take_secondary_error() {
                return Err(DriverError::from_source(err));
            }
            return Ok(());
        }
        let mut timeout_ms = if cycle.max_wait().is_zero() {
            0
        } else {
            u32::try_from(cycle.max_wait().as_millis()).unwrap_or(u32::MAX - 1)
        };
        if timeout_ms == 0
            && self.shared.active_ops() == 0
            && !self
                .shared
                .ioring
                .get()
                .and_then(|r| r.as_ref().ok())
                .is_some_and(|e| e.has_in_flight())
        {
            return Ok(());
        }
        if let Some(Ok(rio)) = self.shared.rio.get() {
            if timeout_ms == 0 {
                let _ = rio.try_dequeue_ready().map_err(DriverError::from_source)?;
            } else if rio.drain_or_arm_notify().map_err(DriverError::from_source)? {
                // Completions woke runnable tasks without needing to sleep in IOCP.
                timeout_ms = 0;
            }
        }
        drain_iocp(&self.shared, timeout_ms, None).map_err(DriverError::from_source)?;
        Ok(())
    }

    fn shutdown(mut self) -> Result<(), DriverError> {
        self.shared.submit_state.fetch_or(SUBMIT_CLOSED_BIT, Ordering::AcqRel);
        // SAFETY: Waking secondary waiter thread to exit cleanly.
        unsafe {
            PostQueuedCompletionStatus(self.shared.port.as_raw(), 0, SHUTDOWN_KEY, ptr::null());
        }
        if let Some(handle) = self.secondary_thread.take() {
            let _ = handle.join();
        }
        if let Some(Ok(ioring)) = self.shared.ioring.get() {
            ioring.shutdown();
        }
        // Drain any already-queued or `CancelIoEx`-cancelled completions owned by this driver
        // before dropping it so kernel references and `MemoryGuard`s are reclaimed.
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(50);
        loop {
            let rio_progressed = self
                .shared
                .rio
                .get()
                .and_then(|r| r.as_ref().ok())
                .is_some_and(|rio| rio.try_dequeue_ready().unwrap_or(false));
            let ioring_progressed = self
                .shared
                .ioring
                .get()
                .and_then(|r| r.as_ref().ok())
                .is_some_and(|ioring| ioring.drain_cq());
            let iocp_progressed = drain_iocp(&self.shared, 0, None).unwrap_or(false);
            let progressed = rio_progressed || ioring_progressed || iocp_progressed;
            let pending_ops = self.shared.active_ops()
                + usize::from(
                    self.shared
                        .ioring
                        .get()
                        .and_then(|r| r.as_ref().ok())
                        .is_some_and(|e| e.has_in_flight()),
                );
            if pending_ops == 0 || std::time::Instant::now() >= deadline {
                break;
            }
            if !progressed {
                let _ = drain_iocp(&self.shared, 2, None);
            }
        }
        Ok(())
    }
}

fn secondary_waiter_loop(shared: &Arc<WinShared>, owner_waker: &Waker) {
    while !shared.is_closed() {
        if let Some(Ok(rio)) = shared.rio.get() {
            match rio.drain_or_arm_notify() {
                Ok(true) => {
                    owner_waker.wake_by_ref();
                    continue;
                }
                Ok(false) => {}
                Err(err) => {
                    shared.record_secondary_error(err);
                    owner_waker.wake_by_ref();
                    break;
                }
            }
        }
        match drain_iocp(shared, INFINITE, Some(owner_waker)) {
            Ok(false) => {}
            Ok(true) => break,
            Err(err) => {
                shared.record_secondary_error(err);
                owner_waker.wake_by_ref();
                break;
            }
        }
    }
}

fn drain_iocp(shared: &Arc<WinShared>, timeout_ms: u32, owner_waker: Option<&Waker>) -> io::Result<bool> {
    let mut entries: [MaybeUninit<OVERLAPPED_ENTRY>; 128] = [const { MaybeUninit::uninit() }; 128];
    let mut count: u32 = 0;
    // SAFETY: `entries` is valid for 128 outputs on live worker IOCP handle; kernel initializes `count` entries.
    let ok = unsafe {
        GetQueuedCompletionStatusEx(
            shared.port.as_raw(),
            entries.as_mut_ptr().cast::<OVERLAPPED_ENTRY>(),
            128,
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
    // SAFETY: `GetQueuedCompletionStatusEx` initialized the first `count` entries.
    let ready = unsafe { std::slice::from_raw_parts(entries.as_ptr().cast::<OVERLAPPED_ENTRY>(), count as usize) };
    for entry in ready {
        match entry.lpCompletionKey {
            SHUTDOWN_KEY => shutdown = true,
            RIO_CQ_KEY => {
                if let Some(Ok(rio)) = shared.rio.get()
                    && rio.drain_rio_cq()?
                {
                    woke_any = true;
                }
            }
            IORING_CQ_KEY => {
                if let Some(Ok(ioring)) = shared.ioring.get()
                    && ioring.drain_cq()
                {
                    woke_any = true;
                }
            }
            OP_KEY if !entry.lpOverlapped.is_null() => {
                // SAFETY: `OVERLAPPED` is at offset 0 of `#[repr(C)] OpState`; kernel holds one `refs` count.
                let op = unsafe { NonNull::new_unchecked(entry.lpOverlapped.cast::<OpState>()) };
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
                // SAFETY: Kernel ref keeps `op` valid through `complete`.
                let op_ref = unsafe { &*op.as_ptr() };
                op_ref.complete(res);
                shared.end_op();
                // SAFETY: Releasing kernel ref immediately after completion.
                unsafe {
                    OpState::release(op);
                }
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

const OP_EMPTY: u8 = 0;
const OP_REGISTERING: u8 = 1;
const OP_WAITING: u8 = 2;
const OP_COMPLETED: u8 = 3;
const OP_SUBMITTING: u8 = 4;

pub(crate) const OP_POOL_MAX: usize = 64;

pub(crate) struct PooledBoxes<T>(pub(crate) Vec<NonNull<T>>);

impl<T> Drop for PooledBoxes<T> {
    fn drop(&mut self) {
        for ptr in self.0.drain(..) {
            // SAFETY: Every pointer in the freelist came from `Box::into_raw` with unique ownership.
            drop(unsafe { Box::from_raw(ptr.as_ptr()) });
        }
    }
}

thread_local! {
    static IOCP_OP_POOL: RefCell<PooledBoxes<OpState>> = const { RefCell::new(PooledBoxes(Vec::new())) };
    static RIO_OP_POOL: RefCell<PooledBoxes<RioOpState>> = const { RefCell::new(PooledBoxes(Vec::new())) };
}

#[repr(C)]
pub(crate) struct OpState {
    overlapped: UnsafeCell<OVERLAPPED>,
    state: AtomicU8,
    refs: AtomicU8,
    result: UnsafeCell<Option<io::Result<u32>>>,
    waker: UnsafeCell<Option<Waker>>,
    guard: UnsafeCell<Option<MemoryGuard>>,
    /// Inline peer address storage for `WSARecvFrom`, heap-pinned inside `OpState` until both refs drop.
    peer_addr: UnsafeCell<(SOCKADDR_IN, i32)>,
    has_peer_addr: UnsafeCell<bool>,
}

#[expect(
    clippy::non_send_fields_in_send_ty,
    reason = "OVERLAPPED contains raw HANDLE fields but is exclusively kernel-owned while in-flight"
)]
// SAFETY: Synchronized via the 5-state `state` atomic protocol and 2-ref `refs` lifetime count.
unsafe impl Send for OpState {}
// SAFETY: See `Send` impl above.
unsafe impl Sync for OpState {}

impl OpState {
    #[inline]
    pub(crate) fn acquire(offset: u64) -> NonNull<Self> {
        let ptr = IOCP_OP_POOL
            .try_with(|pool| pool.borrow_mut().0.pop())
            .ok()
            .flatten()
            .unwrap_or_else(|| {
                // SAFETY: `OVERLAPPED` and `SOCKADDR_IN` are C POD valid when zeroed.
                let overlapped = UnsafeCell::new(unsafe { std::mem::zeroed() });
                // SAFETY: `SOCKADDR_IN` is C POD valid when zeroed.
                let peer_addr = UnsafeCell::new((
                    unsafe { std::mem::zeroed::<SOCKADDR_IN>() },
                    i32::try_from(size_of::<SOCKADDR_IN>()).expect("SOCKADDR_IN fits i32"),
                ));
                let boxed = Box::new(Self {
                    overlapped,
                    state: AtomicU8::new(OP_SUBMITTING),
                    refs: AtomicU8::new(2),
                    result: UnsafeCell::new(None),
                    waker: UnsafeCell::new(None),
                    guard: UnsafeCell::new(None),
                    peer_addr,
                    has_peer_addr: UnsafeCell::new(false),
                });
                NonNull::from(Box::leak(boxed))
            });

        // SAFETY: Sole owner after popping from TLS freelist (or fresh allocation).
        let state = unsafe { &mut *ptr.as_ptr() };
        let ov = state.overlapped.get_mut();
        ov.Internal = 0;
        ov.InternalHigh = 0;
        #[expect(clippy::cast_possible_truncation, reason = "low 32 bits of 64-bit Win32 file offset")]
        {
            ov.Anonymous.Anonymous.Offset = offset as u32;
            ov.Anonymous.Anonymous.OffsetHigh = (offset >> 32) as u32;
        }
        ov.hEvent = ptr::null_mut();
        state.state.store(OP_SUBMITTING, Ordering::Relaxed);
        state.refs.store(2, Ordering::Release);
        ptr
    }

    #[inline]
    pub(crate) fn overlapped_ptr(op: NonNull<Self>) -> *mut OVERLAPPED {
        // SAFETY: `overlapped` is at offset 0 of `#[repr(C)] OpState`.
        unsafe { (*op.as_ptr()).overlapped.get() }
    }

    /// Initializes the inline heap-pinned `(SOCKADDR_IN, i32)` storage before `WSARecvFrom`
    /// so Winsock's raw address pointers remain valid until kernel completion even on cancel,
    /// with zero heap allocation.
    ///
    /// # Safety
    ///
    /// Must only be called by the submitting thread before invoking `WSARecvFrom`.
    #[inline]
    pub(crate) unsafe fn install_peer_addr(op: NonNull<Self>) -> (*mut SOCKADDR_IN, *mut i32) {
        // SAFETY: Exclusive owner prior to submitting `WSARecvFrom`.
        let state = unsafe { &mut *op.as_ptr() };
        let peer = state.peer_addr.get_mut();
        // SAFETY: `SOCKADDR_IN` is plain C POD valid when zeroed.
        peer.0 = unsafe { std::mem::zeroed::<SOCKADDR_IN>() };
        peer.1 = i32::try_from(size_of::<SOCKADDR_IN>()).expect("SOCKADDR_IN fits i32");
        *state.has_peer_addr.get_mut() = true;
        (&raw mut peer.0, &raw mut peer.1)
    }

    #[inline]
    unsafe fn read_peer_addr(&self) -> Option<SocketAddr> {
        // SAFETY: Caller synchronized with completion (or holds sole ownership on sync completion).
        unsafe { *self.has_peer_addr.get() }.then(|| {
            // SAFETY: Kernel finished writing `peer_addr.0` before completing.
            let sa = unsafe { &(*self.peer_addr.get()).0 };
            from_sockaddr_in(sa)
        })
    }

    /// Reclaims `op` on synchronous completion/rejection when the kernel never queued an IOCP packet.
    ///
    /// # Safety
    ///
    /// Caller must be the sole owner of `op` (no IOCP completion packet will arrive).
    #[inline]
    pub(crate) unsafe fn recycle_sole_owner(op: NonNull<Self>) {
        // SAFETY: Sole owner of `op`.
        unsafe {
            Self::recycle_to_pool(op);
        }
    }

    #[inline]
    unsafe fn recycle_to_pool(op: NonNull<Self>) {
        // SAFETY: Sole owner of `op`; reset slots without locking.
        let state = unsafe { &mut *op.as_ptr() };
        *state.guard.get_mut() = None;
        *state.has_peer_addr.get_mut() = false;
        *state.result.get_mut() = None;
        *state.waker.get_mut() = None;
        let recycled = IOCP_OP_POOL
            .try_with(|pool| {
                let mut guard = pool.borrow_mut();
                if guard.0.len() < OP_POOL_MAX {
                    guard.0.push(op);
                    true
                } else {
                    false
                }
            })
            .unwrap_or(false);
        if !recycled {
            // SAFETY: Sole owner of `Box::into_raw` allocation.
            drop(unsafe { Box::from_raw(op.as_ptr()) });
        }
    }

    /// Releases one reference to an async `OpState`, recycling it to the TLS pool when the final ref drops.
    ///
    /// # Safety
    ///
    /// Caller must hold one of the two references created by [`OpState::acquire`].
    #[inline]
    pub(crate) unsafe fn release(op: NonNull<Self>) {
        // SAFETY: Caller holds a live ref keeping `op` valid for `fetch_sub`.
        if unsafe { (*op.as_ptr()).refs.fetch_sub(1, Ordering::AcqRel) } == 1 {
            // SAFETY: Sole owner after final ref drop.
            unsafe {
                Self::recycle_to_pool(op);
            }
        }
    }

    #[inline]
    pub(crate) fn complete(&self, result: io::Result<u32>) {
        // SAFETY: Only `complete()` writes `result`, synchronized via `AcqRel` swap to `OP_COMPLETED`.
        unsafe { *self.result.get() = Some(result) };
        let prev = self.state.swap(OP_COMPLETED, Ordering::AcqRel);
        match prev {
            OP_EMPTY | OP_REGISTERING => {
                // SAFETY: `AcqRel` swap synchronized with `finish_submit`'s `OP_EMPTY` publication;
                // `poll()` never touches `guard`.
                unsafe { *self.guard.get() = None };
            }
            OP_WAITING => {
                // SAFETY: Exclusive access to `guard` and `waker` after swapping `OP_WAITING -> OP_COMPLETED`.
                unsafe { *self.guard.get() = None };
                // SAFETY: See above.
                if let Some(w) = unsafe { (*self.waker.get()).take() } {
                    w.wake();
                }
            }
            // `OP_SUBMITTING`: `finish_submit` is still installing `guard` and will observe
            // `OP_COMPLETED` on its CAS and clean up `guard` + harvest `result` itself.
            _ => {}
        }
    }
}

pub(crate) enum IocpOpFuture {
    Ready {
        result: Option<io::Result<u32>>,
        peer: Option<SocketAddr>,
    },
    Pending {
        handle: usize,
        op: Option<NonNull<OpState>>,
        peer_out: Option<SocketAddr>,
    },
}

// SAFETY: `OpState` is synchronized via atomic `state` + `refs`; `handle` is an OS handle provenance integer.
unsafe impl Send for IocpOpFuture {}

impl IocpOpFuture {
    #[inline]
    pub(crate) const fn ready(result: io::Result<u32>) -> Self {
        Self::Ready {
            result: Some(result),
            peer: None,
        }
    }

    #[inline]
    pub(crate) const fn ready_with_peer(result: io::Result<u32>, peer: Option<SocketAddr>) -> Self {
        Self::Ready {
            result: Some(result),
            peer,
        }
    }

    #[inline]
    pub(crate) fn pending(handle: HANDLE, op: NonNull<OpState>) -> Self {
        Self::Pending {
            handle: handle.expose_provenance(),
            op: Some(op),
            peer_out: None,
        }
    }

    #[inline]
    pub(crate) fn try_into_ready(mut self) -> Result<io::Result<u32>, Self> {
        if let Self::Ready { result, .. } = &mut self {
            Ok(result.take().expect("fresh Ready contains result"))
        } else {
            Err(self)
        }
    }

    #[inline]
    pub(crate) async fn await_with_peer(mut self) -> io::Result<(u32, SocketAddr)> {
        let n = (&mut self).await?;
        let peer = match self {
            Self::Ready { peer, .. } | Self::Pending { peer_out: peer, .. } => {
                peer.unwrap_or_else(|| SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0)))
            }
        };
        Ok((n, peer))
    }
}

impl Future for IocpOpFuture {
    type Output = io::Result<u32>;

    #[inline]
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        match &mut *self {
            Self::Ready { result, .. } => Poll::Ready(result.take().expect("IocpOpFuture must not be polled after completion")),
            Self::Pending { op, peer_out, .. } => {
                let op_ptr = op.expect("IocpOpFuture must not be polled after completion");
                // SAFETY: `Pending` holds one `refs` count keeping `op_ptr` valid.
                let state = unsafe { &*op_ptr.as_ptr() };

                // Lock-free fast path: already completed.
                if state.state.load(Ordering::Acquire) == OP_COMPLETED {
                    // SAFETY: `Acquire` observed `OP_COMPLETED`, synchronizing with `complete()`.
                    let res = unsafe { (*state.result.get()).take().expect("completed IOCP op missing result") };
                    // SAFETY: Kernel finished writing `peer_addr` before completing.
                    *peer_out = unsafe { state.read_peer_addr() };
                    // Disarm BEFORE releasing caller ref so `Drop` never double-releases `op_ptr`!
                    *op = None;
                    // SAFETY: Transferring caller ref out of `Pending`.
                    unsafe {
                        OpState::release(op_ptr);
                    }
                    return Poll::Ready(res);
                }

                // Lock-free waker registration.
                loop {
                    let cur = state.state.load(Ordering::Acquire);
                    if cur == OP_COMPLETED {
                        // SAFETY: `Acquire` observed `OP_COMPLETED`.
                        let res = unsafe { (*state.result.get()).take().expect("completed IOCP op missing result") };
                        // SAFETY: Kernel finished writing `peer_addr` before completing.
                        *peer_out = unsafe { state.read_peer_addr() };
                        *op = None;
                        // SAFETY: Transferring caller ref out of `Pending`.
                        unsafe {
                            OpState::release(op_ptr);
                        }
                        return Poll::Ready(res);
                    }
                    if cur == OP_REGISTERING {
                        std::hint::spin_loop();
                        continue;
                    }
                    if state
                        .state
                        .compare_exchange(cur, OP_REGISTERING, Ordering::Acquire, Ordering::Acquire)
                        .is_ok()
                    {
                        // SAFETY: Exclusive writer to `waker` while in `OP_REGISTERING`.
                        unsafe {
                            *state.waker.get() = Some(cx.waker().clone());
                        }
                        if state
                            .state
                            .compare_exchange(OP_REGISTERING, OP_WAITING, Ordering::AcqRel, Ordering::Acquire)
                            .is_ok()
                        {
                            return Poll::Pending;
                        }
                        // `complete()` swapped `OP_REGISTERING -> OP_COMPLETED` while we wrote `waker`.
                        // SAFETY: Sole access to `waker`, `result`, and `peer_addr` now.
                        unsafe { *state.waker.get() = None };
                        // SAFETY: See above.
                        let res = unsafe { (*state.result.get()).take().expect("completed IOCP op missing result") };
                        // SAFETY: See above.
                        *peer_out = unsafe { state.read_peer_addr() };
                        *op = None;
                        // SAFETY: Transferring caller ref out of `Pending`.
                        unsafe {
                            OpState::release(op_ptr);
                        }
                        return Poll::Ready(res);
                    }
                }
            }
        }
    }
}

impl Drop for IocpOpFuture {
    fn drop(&mut self) {
        if let Self::Pending { handle, op, .. } = self
            && let Some(op_ptr) = op.take()
        {
            let raw_handle: HANDLE = ptr::with_exposed_provenance_mut(*handle);
            let ov = OpState::overlapped_ptr(op_ptr);
            // SAFETY: Caller holds one ref keeping `op_ptr` alive during `CancelIoEx`; kernel retains `guard` + `peer_addr`.
            unsafe {
                CancelIoEx(raw_handle, ov);
            }
            // SAFETY: Releasing caller's ref on `op_ptr` after initiating cancellation.
            unsafe {
                OpState::release(op_ptr);
            }
        }
    }
}

#[inline]
pub(crate) fn finish_submit<F>(
    submit_state: &AtomicUsize,
    handle: HANDLE,
    op: NonNull<OpState>,
    sync_ok: bool,
    sync_bytes: u32,
    err_code: i32,
    guard_fn: F,
) -> IocpOpFuture
where
    F: FnOnce() -> Option<MemoryGuard>,
{
    if sync_ok {
        // Read `peer_addr` (if attached for `WSARecvFrom`) before recycling `op`.
        // SAFETY: Sole owner on synchronous completion (`FILE_SKIP_COMPLETION_PORT_ON_SUCCESS`).
        let state = unsafe { &*op.as_ptr() };
        // SAFETY: Sole owner synchronized on sync completion.
        let peer = unsafe { state.read_peer_addr() };
        // SAFETY: No IOCP packet was queued.
        unsafe {
            OpState::recycle_sole_owner(op);
        }
        end_op_atomic(submit_state);
        return IocpOpFuture::ready_with_peer(Ok(sync_bytes), peer);
    }
    if err_code == ERROR_IO_PENDING.cast_signed() || err_code == WSA_IO_PENDING {
        // SAFETY: Caller holds one ref keeping `op` valid; while `state == OP_SUBMITTING`,
        // `complete()` never touches `guard`, giving us exclusive write access.
        let state = unsafe { &*op.as_ptr() };
        // SAFETY: Exclusive write to `guard` during `OP_SUBMITTING`.
        unsafe { *state.guard.get() = guard_fn() };
        if state
            .state
            .compare_exchange(OP_SUBMITTING, OP_EMPTY, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            return IocpOpFuture::pending(handle, op);
        }
        // `complete()` raced while in `OP_SUBMITTING`: `complete()` observed `OP_SUBMITTING`
        // and left `guard`, `result`, and `peer_addr` exclusively for us to harvest.
        // SAFETY: `Acquire` failure ordering synchronized with `complete()`'s `AcqRel` swap.
        unsafe { *state.guard.get() = None };
        // SAFETY: See above.
        let res = unsafe { (*state.result.get()).take().expect("completed IOCP op missing result") };
        // SAFETY: See above.
        let peer = unsafe { state.read_peer_addr() };
        // SAFETY: Kernel already released (or will release) its ref; release caller's ref now.
        unsafe {
            OpState::release(op);
        }
        return IocpOpFuture::ready_with_peer(res, peer);
    }
    // SAFETY: Sync error; kernel rejected op and will never post an IOCP packet.
    unsafe {
        OpState::recycle_sole_owner(op);
    }
    end_op_atomic(submit_state);
    IocpOpFuture::ready(Err(io::Error::from_raw_os_error(err_code)))
}

const RIO_EMPTY: u8 = 0;
const RIO_REGISTERING: u8 = 1;
const RIO_WAITING: u8 = 2;
const RIO_COMPLETED: u8 = 3;

/// RAII guard for raw Winsock `SOCKET` handles during async `AcceptEx`/`ConnectEx` setup
/// so canceling or dropping the future never leaks the underlying socket handle.
pub(crate) struct SocketGuard(Option<SOCKET>);

impl SocketGuard {
    #[inline]
    pub(crate) const fn new(socket: SOCKET) -> Self {
        Self(Some(socket))
    }

    #[inline]
    pub(crate) const fn raw(&self) -> SOCKET {
        self.0.expect("SocketGuard accessed after disarm")
    }

    #[inline]
    pub(crate) fn into_raw(mut self) -> SOCKET {
        self.0.take().expect("SocketGuard disarmed twice")
    }
}

impl Drop for SocketGuard {
    fn drop(&mut self) {
        if let Some(socket) = self.0.take() {
            // SAFETY: Uncommitted owned Winsock socket closed once on error or cancellation.
            unsafe {
                windows_sys::Win32::Networking::WinSock::closesocket(socket);
            }
        }
    }
}

/// Optional secondary lifetime/slot retainer stored in [`RioOpState`] until kernel completion
/// (retains custom [`RioRegisteredPool`] registrations and RIO UDP address regions/slots across
/// socket drop or future cancellation).
pub(crate) enum RioExtraGuard {
    None,
    Pool {
        reg: Option<Arc<RioRegisteredPool>>,
    },
    Region {
        _region: Arc<PinnedRegion>,
        reg: Option<Arc<RioRegisteredPool>>,
    },
    SendAddrSlot {
        _region: Arc<PinnedRegion>,
        reg: Option<Arc<RioRegisteredPool>>,
        pool: Arc<Mutex<smallvec::SmallVec<[usize; 32]>>>,
        slot: usize,
    },
}

impl RioExtraGuard {
    #[inline]
    pub(crate) fn into_pool_reg(mut self) -> Option<Arc<RioRegisteredPool>> {
        match &mut self {
            Self::None => None,
            Self::Pool { reg } | Self::Region { reg, .. } | Self::SendAddrSlot { reg, .. } => reg.take(),
        }
    }

    #[inline]
    pub(crate) fn attach_pool_reg(&mut self, pool_reg: Option<Arc<RioRegisteredPool>>) {
        match self {
            Self::Pool { reg } | Self::Region { reg, .. } | Self::SendAddrSlot { reg, .. } => {
                *reg = pool_reg;
            }
            Self::None => {
                if pool_reg.is_some() {
                    *self = Self::Pool { reg: pool_reg };
                }
            }
        }
    }
}

impl Drop for RioExtraGuard {
    fn drop(&mut self) {
        if let Self::SendAddrSlot { pool, slot, .. } = self {
            pool.lock().push(*slot);
        }
    }
}

pub(crate) struct RioOpState {
    state: AtomicU8,
    refs: AtomicU8,
    result: UnsafeCell<Option<io::Result<u32>>>,
    waker: UnsafeCell<Option<Waker>>,
    /// Released BEFORE `guard` and `extra` on completion.
    locks: UnsafeCell<BorrowedLocks>,
    guard: UnsafeCell<Option<MemoryGuard>>,
    extra: UnsafeCell<RioExtraGuard>,
}

// SAFETY: Synchronized via the 4-state `state` atomic protocol and 2-ref `refs` lifetime count.
unsafe impl Send for RioOpState {}
// SAFETY: See `Send` impl above.
unsafe impl Sync for RioOpState {}

impl RioOpState {
    #[inline]
    pub(crate) fn acquire_prepared(prepared: PreparedRioOp) -> NonNull<Self> {
        Self::acquire_with_extra(prepared.guard, prepared.locks, prepared.extra)
    }

    #[inline]
    pub(crate) fn acquire_with_extra(guard: MemoryGuard, locks: BorrowedLocks, extra: RioExtraGuard) -> NonNull<Self> {
        let ptr = RIO_OP_POOL
            .try_with(|pool| pool.borrow_mut().0.pop())
            .ok()
            .flatten()
            .unwrap_or_else(|| {
                let boxed = Box::new(Self {
                    state: AtomicU8::new(RIO_EMPTY),
                    refs: AtomicU8::new(2),
                    result: UnsafeCell::new(None),
                    waker: UnsafeCell::new(None),
                    locks: UnsafeCell::new(BorrowedLocks::Empty),
                    guard: UnsafeCell::new(None),
                    extra: UnsafeCell::new(RioExtraGuard::None),
                });
                NonNull::from(Box::leak(boxed))
            });

        // SAFETY: Sole owner after popping from TLS freelist (or fresh allocation).
        let state = unsafe { &mut *ptr.as_ptr() };
        *state.locks.get_mut() = locks;
        *state.guard.get_mut() = Some(guard);
        *state.extra.get_mut() = extra;
        *state.result.get_mut() = None;
        *state.waker.get_mut() = None;
        state.state.store(RIO_EMPTY, Ordering::Relaxed);
        state.refs.store(2, Ordering::Release);
        let _ = ptr.as_ptr().expose_provenance();
        ptr
    }

    /// Reclaims `op` on synchronous submission rejection when no RIO completion will arrive.
    ///
    /// # Safety
    ///
    /// Caller must be the sole owner of `op`.
    #[inline]
    pub(crate) unsafe fn recycle_sole_owner(op: NonNull<Self>) {
        // SAFETY: Sole owner of `op`.
        unsafe {
            Self::recycle_to_pool(op);
        }
    }

    #[inline]
    unsafe fn recycle_to_pool(op: NonNull<Self>) {
        // SAFETY: Sole owner of `op`; gain `&mut Self` to drop locks BEFORE guard/extra cleanly.
        let state = unsafe { &mut *op.as_ptr() };
        *state.locks.get_mut() = BorrowedLocks::Empty;
        *state.guard.get_mut() = None;
        *state.extra.get_mut() = RioExtraGuard::None;
        *state.result.get_mut() = None;
        *state.waker.get_mut() = None;
        let recycled = RIO_OP_POOL
            .try_with(|pool| {
                let mut guard = pool.borrow_mut();
                if guard.0.len() < OP_POOL_MAX {
                    guard.0.push(op);
                    true
                } else {
                    false
                }
            })
            .unwrap_or(false);
        if !recycled {
            // SAFETY: Sole owner of `Box::into_raw` allocation.
            drop(unsafe { Box::from_raw(op.as_ptr()) });
        }
    }

    /// Releases one reference to a `RioOpState`, recycling it to the TLS pool when the final ref drops.
    ///
    /// # Safety
    ///
    /// Caller must hold one of the two references created by [`RioOpState::acquire`].
    #[inline]
    pub(crate) unsafe fn release(op: NonNull<Self>) {
        // SAFETY: Caller holds a live ref keeping `op` valid for `fetch_sub`.
        if unsafe { (*op.as_ptr()).refs.fetch_sub(1, Ordering::AcqRel) } == 1 {
            // SAFETY: Sole owner after final ref drop.
            unsafe {
                Self::recycle_to_pool(op);
            }
        }
    }

    #[inline]
    pub(crate) fn complete(&self, result: io::Result<u32>) {
        // SAFETY: Completion path holds exclusive ownership of `locks` until `RIO_COMPLETED`.
        unsafe { *self.locks.get() = BorrowedLocks::Empty };
        // SAFETY: Completion path holds exclusive ownership of `guard` until `RIO_COMPLETED` (released after locks).
        unsafe { *self.guard.get() = None };
        // SAFETY: Completion path holds exclusive ownership of `extra` until `RIO_COMPLETED`.
        unsafe { *self.extra.get() = RioExtraGuard::None };
        // SAFETY: Completion path holds exclusive ownership of `result` until `RIO_COMPLETED`.
        unsafe { *self.result.get() = Some(result) };
        let prev = self.state.swap(RIO_COMPLETED, Ordering::AcqRel);
        if prev == RIO_WAITING {
            // SAFETY: `AcqRel` swap synchronized with `poll()`'s `REGISTERING -> WAITING` CAS;
            // we now have exclusive access to `waker`.
            if let Some(w) = unsafe { (*self.waker.get()).take() } {
                w.wake();
            }
        }
    }
}

#[inline]
pub(crate) fn poll_rio_op_slot(slot: &mut Option<NonNull<RioOpState>>, rio: &RioEngine, cx: &mut Context<'_>) -> Poll<io::Result<u32>> {
    let op_ptr = slot.expect("RIO future must not be polled after completion");
    // SAFETY: `slot` holds one ref keeping `op_ptr` valid.
    let op = unsafe { &*op_ptr.as_ptr() };

    // Lock-free fast path 1: already completed.
    if op.state.load(Ordering::Acquire) == RIO_COMPLETED {
        // SAFETY: `Acquire` observed `RIO_COMPLETED`, synchronizing with `complete()`.
        let res = unsafe { (*op.result.get()).take().expect("completed RIO op missing result") };
        *slot = None;
        // SAFETY: Transferring caller ref out of `slot`.
        unsafe {
            RioOpState::release(op_ptr);
        }
        return Poll::Ready(res);
    }

    // Lock-free fast path 2: drain user-space RIO_CQ directly without touching RIONotify.
    if rio.try_dequeue_ready().unwrap_or(false) && op.state.load(Ordering::Acquire) == RIO_COMPLETED {
        // SAFETY: `Acquire` observed `RIO_COMPLETED`.
        let res = unsafe { (*op.result.get()).take().expect("completed RIO op missing result") };
        *slot = None;
        // SAFETY: Transferring caller ref out of `slot`.
        unsafe {
            RioOpState::release(op_ptr);
        }
        return Poll::Ready(res);
    }

    // Lock-free waker registration.
    loop {
        let cur = op.state.load(Ordering::Acquire);
        if cur == RIO_COMPLETED {
            // SAFETY: `Acquire` observed `RIO_COMPLETED`.
            let res = unsafe { (*op.result.get()).take().expect("completed RIO op missing result") };
            *slot = None;
            // SAFETY: Transferring caller ref out of `slot`.
            unsafe {
                RioOpState::release(op_ptr);
            }
            return Poll::Ready(res);
        }
        if cur == RIO_REGISTERING {
            std::hint::spin_loop();
            continue;
        }
        if op
            .state
            .compare_exchange(cur, RIO_REGISTERING, Ordering::Acquire, Ordering::Acquire)
            .is_ok()
        {
            // SAFETY: Only this thread enters `RIO_REGISTERING`; `complete()` does not read `waker` while `RIO_REGISTERING`.
            unsafe {
                *op.waker.get() = Some(cx.waker().clone());
            }
            if op
                .state
                .compare_exchange(RIO_REGISTERING, RIO_WAITING, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                return Poll::Pending;
            }
            // `complete()` swapped `RIO_REGISTERING -> RIO_COMPLETED` while we wrote `waker`.
            // SAFETY: Sole access to `waker` and `result`.
            unsafe { *op.waker.get() = None };
            // SAFETY: See above.
            let res = unsafe { (*op.result.get()).take().expect("completed RIO op missing result") };
            *slot = None;
            // SAFETY: Transferring caller ref out of `slot`.
            unsafe {
                RioOpState::release(op_ptr);
            }
            return Poll::Ready(res);
        }
    }
}

/// `'static` RIO operation future used when stored inside long-lived queues (`RioConcurrentReader`, `RioUdpSocket`).
pub(crate) struct RioOpFuture {
    op: Option<NonNull<RioOpState>>,
    rio: Arc<RioEngine>,
}

// SAFETY: `RioOpState` is synchronized via atomic `state` + `refs`; `RioEngine` is `Send + Sync`.
unsafe impl Send for RioOpFuture {}

impl RioOpFuture {
    #[inline]
    pub(crate) const fn new(op: NonNull<RioOpState>, rio: Arc<RioEngine>) -> Self {
        Self { op: Some(op), rio }
    }
}

impl Drop for RioOpFuture {
    fn drop(&mut self) {
        if let Some(op_ptr) = self.op.take() {
            // SAFETY: `RioOpFuture` holds one ref; dropping it releases our half while kernel retains its ref.
            unsafe {
                RioOpState::release(op_ptr);
            }
        }
    }
}

impl Future for RioOpFuture {
    type Output = io::Result<u32>;

    #[inline]
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = &mut *self;
        poll_rio_op_slot(&mut this.op, &this.rio, cx)
    }
}

/// Zero-`Arc`-clone RIO operation future borrowing `&RioEngine` directly across `.await`.
pub(crate) struct RioBorrowOpFuture<'a> {
    op: Option<NonNull<RioOpState>>,
    rio: &'a RioEngine,
}

// SAFETY: `RioOpState` is synchronized via atomic `state` + `refs`; `RioEngine` is `Sync`.
unsafe impl Send for RioBorrowOpFuture<'_> {}

impl<'a> RioBorrowOpFuture<'a> {
    #[inline]
    pub(crate) const fn new(op: NonNull<RioOpState>, rio: &'a RioEngine) -> Self {
        Self { op: Some(op), rio }
    }
}

impl Drop for RioBorrowOpFuture<'_> {
    fn drop(&mut self) {
        if let Some(op_ptr) = self.op.take() {
            // SAFETY: Releasing caller's ref; kernel keeps its ref + `MemoryGuard` until completion.
            unsafe {
                RioOpState::release(op_ptr);
            }
        }
    }
}

impl Future for RioBorrowOpFuture<'_> {
    type Output = io::Result<u32>;

    #[inline]
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = &mut *self;
        poll_rio_op_slot(&mut this.op, this.rio, cx)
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
pub(crate) async fn disconnect_ex_socket(submit_state: &AtomicUsize, socket: SOCKET) -> io::Result<()> {
    let disconnect_fn = load_disconnect_ex(socket)?.ok_or_else(|| io::Error::other("DisconnectEx function pointer unavailable"))?;
    let fut = {
        try_begin_op_atomic(submit_state)?;
        let op = OpState::acquire(0);
        let ov = OpState::overlapped_ptr(op);
        // SAFETY: Valid IOCP-associated Winsock socket and pinned `OVERLAPPED` in `op`.
        let ok = unsafe { disconnect_fn(socket, ov, 0, 0) };
        let err = if ok != 0 {
            0
        } else {
            // SAFETY: Reading Winsock error immediately after `DisconnectEx`.
            unsafe { WSAGetLastError() }
        };
        finish_submit(submit_state, socket as HANDLE, op, ok != 0, 0, err, || None)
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

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    use arty::runtime::Runtime;
    use bytesbuf::BytesBuf;
    use bytesbuf_io::ext::ReadExt as _;
    use bytesbuf_io::{Read as _, Write as _};

    use super::windows_context;
    use crate::config::{IoConfig, NetBackend, configure};
    use crate::fs::{File, OpenOptions};
    use crate::net::{TcpListener, TcpStream};

    #[test]
    #[cfg_attr(miri, ignore = "exercises Windows IoRing/RIO kernel syscalls unsupported by Miri")]
    fn ioring_disk_to_rio_network_uses_zero_shadow_copies() {
        let runtime = Runtime::builder().build().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("whitebox_zc.bin");

        runtime
            .scheduler()
            .block_on(|cx| async move {
                configure(&cx, IoConfig::new().net(NetBackend::Rio)).unwrap();
                let mut file = File::open(&cx, &path, OpenOptions::new().read(true).write(true).create(true).truncate(true)).unwrap();
                let pattern: Vec<u8> = (0..16384_usize).map(|i| u8::try_from((i * 19) % 251).unwrap()).collect();
                file.write(BytesBuf::from_slice(&pattern).into_view()).await.unwrap();
                file.set_position(0);
                let disk_view = file.read().await.unwrap().into_view();

                let mut listener = TcpListener::bind(&cx, SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)).unwrap();
                let addr = listener.local_addr().unwrap();
                let server = cx.scheduler().spawn(move |_| async move {
                    let (mut stream, _) = listener.accept().await.unwrap();
                    let mut got = Vec::with_capacity(16384);
                    while got.len() < 16384 {
                        got.extend_from_slice(&stream.read().await.unwrap().into_view().to_vec());
                    }
                    got
                });

                let mut client = TcpStream::connect(&cx, addr).await.unwrap();
                let win = windows_context(&cx).unwrap();
                let (zc_before, sc_before, _) = win.shared().unwrap().rio_stats();
                client.write(disk_view).await.unwrap();
                client.shutdown().await.unwrap();
                let (zc_after, sc_after, _) = win.shared().unwrap().rio_stats();

                assert_eq!(zc_after, zc_before + 1);
                assert_eq!(sc_after, sc_before);
                assert_eq!(server.await.unwrap(), pattern);
            })
            .unwrap();
    }

    #[test]
    #[cfg_attr(miri, ignore = "exercises Windows RIO kernel syscalls unsupported by Miri")]
    fn rio_split_rx_tx_pools_prevent_rx_starvation_and_preserve_zero_copy() {
        const FIRST_MSG: &[u8] = b"hello-tx-pool";
        const SECOND_MSG: &[u8] = b"overflow-ok";

        let runtime = Runtime::builder().build().unwrap();
        runtime
            .scheduler()
            .block_on(|cx| async move {
                // Small 4-slot TX pool and 8-slot RX pool on RIO.
                configure(
                    &cx,
                    IoConfig::new()
                        .net(NetBackend::Rio)
                        .rx_slab_pool(16 * 1024, 8)
                        .tx_slab_pool(16 * 1024, 4),
                )
                .unwrap();

                let mut listener = TcpListener::bind(&cx, SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)).unwrap();
                let addr = listener.local_addr().unwrap();
                let echo_slices = Arc::new(AtomicU64::new(0));
                let echo_slices_server = Arc::clone(&echo_slices);
                let server = cx.scheduler().spawn(move |_| async move {
                    let (mut stream, _) = listener.accept().await.unwrap();
                    let first = stream.read_exactly(FIRST_MSG.len()).await.unwrap();
                    echo_slices_server.store(u64::try_from(first.slices().count()).unwrap(), Ordering::Release);
                    // Forward RX-pool view directly back to client — must be zero-copy via SlabRegistry!
                    stream.write(first).await.unwrap();
                    let second = stream.read_exactly(SECOND_MSG.len()).await.unwrap();
                    stream.shutdown().await.unwrap();
                    second.to_vec()
                });

                let mut client = TcpStream::connect(&cx, addr).await.unwrap();
                let tx_alloc = client.tx_allocator();
                assert_eq!(tx_alloc.preferred_block_size(), std::num::NonZeroUsize::new(16 * 1024));

                let win = windows_context(&cx).unwrap();
                let (zc_before, sc_before, _) = win.shared().unwrap().rio_stats();

                // 1) Allocate from `tx_allocator()` -> zero-copy RIO send!
                let mut tx_buf = BytesBuf::with_capacity_in(4096, tx_alloc.clone());
                tx_buf.put_slice(FIRST_MSG);
                let tx_view = tx_buf.into_view();
                let client_slices = u64::try_from(tx_view.slices().count()).unwrap();
                client.write(tx_view).await.unwrap();

                // 2) Exhaust ALL 4 TX pool slots concurrently — RX pool must remain completely unstarved!
                let mut held_tx = Vec::new();
                for _ in 0..4 {
                    let mut b = BytesBuf::with_capacity_in(16 * 1024, tx_alloc.clone());
                    b.put_byte_repeated(0xAA, 1024);
                    held_tx.push(b.into_view());
                }
                // Receiving server's echoed RX-pool view still succeeds without WouldBlock!
                let echoed = client.read_exactly(FIRST_MSG.len()).await.unwrap();
                assert_eq!(echoed, FIRST_MSG);

                let (zc_mid, sc_mid, _) = win.shared().unwrap().rio_stats();
                let server_echo_slices = echo_slices.load(Ordering::Acquire);
                assert!(server_echo_slices >= 1);
                // Both client's TX-pool send AND server's RX-pool echo hit zero-copy (0 shadow copies)!
                assert_eq!(zc_mid, zc_before + client_slices + server_echo_slices);
                assert_eq!(sc_mid, sc_before);

                // 3) Overflowing TX pool falls back gracefully to Global and still sends cleanly!
                let mut overflow_buf = BytesBuf::with_capacity_in(16 * 1024, tx_alloc);
                overflow_buf.put_slice(SECOND_MSG);
                client.write(overflow_buf.into_view()).await.unwrap();
                client.shutdown().await.unwrap();
                drop(held_tx);

                assert_eq!(server.await.unwrap(), SECOND_MSG);
            })
            .unwrap();
    }
}
