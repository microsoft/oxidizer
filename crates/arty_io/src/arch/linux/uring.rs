// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Native Linux `io_uring` engine with tiered capability probing and async
//! TCP, UDP, and File endpoints.

#![cfg(target_os = "linux")]

use std::alloc::Allocator;
use std::cell::{RefCell, UnsafeCell};
use std::collections::VecDeque;
use std::ffi::c_void;
use std::fs::OpenOptions as StdOpenOptions;
use std::io;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::os::fd::IntoRawFd as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::Path;
use std::pin::Pin;
use std::ptr::{self, NonNull};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering};
use std::task::{Context, Poll, Waker};
use std::thread::ThreadId;
use std::time::Duration;

use bytesbuf::raw::MemoryGuard;
use bytesbuf::{BytesBuf, BytesView};
use parking_lot::Mutex;
use smallvec::SmallVec;

use super::sys::{
    IORING_ENTER_GETEVENTS, IORING_FEAT_EXT_ARG, IORING_FEAT_SINGLE_MMAP, IORING_OFF_CQ_RING, IORING_OFF_SQ_RING, IORING_OFF_SQES,
    IORING_OP_ACCEPT, IORING_OP_ASYNC_CANCEL, IORING_OP_CONNECT, IORING_OP_POLL_ADD, IORING_OP_READ, IORING_OP_READ_FIXED, IORING_OP_RECV,
    IORING_OP_RECVMSG, IORING_OP_SEND, IORING_OP_SENDMSG, IORING_OP_SHUTDOWN, IORING_OP_TIMEOUT, IORING_OP_WRITE, IORING_OP_WRITE_FIXED,
    IORING_REGISTER_BUFFERS, IORING_REGISTER_PROBE, IORING_SETUP_COOP_TASKRUN, IORING_SETUP_CQSIZE, IORING_SETUP_DEFER_TASKRUN,
    IORING_SETUP_SINGLE_ISSUER, IORING_UNREGISTER_BUFFERS, IoUringCqe, IoUringGetEventsArg, IoUringParams, IoUringProbe, IoUringSqe,
    KernelTimespec, PROBE_OPS_LEN, io_uring_enter, io_uring_enter_ext, io_uring_register, io_uring_setup,
};
use crate::config_impl::{DEFAULT_READ_CHUNK_SIZE, DirectIo};
use crate::slab::{PinnedSlabPool, RecvPool, SlabRegistry};

const RING_SQ_ENTRIES: u32 = 256;
const RING_CQ_ENTRIES: u32 = 512;

const WAKE_USER_DATA: u64 = 1;
const CANCEL_USER_DATA: u64 = 2;
const TIMEOUT_USER_DATA: u64 = 3;

const OP_EMPTY: u8 = 0;
const OP_REGISTERING: u8 = 1;
const OP_WAITING: u8 = 2;
const OP_COMPLETED: u8 = 3;

const OP_POOL_MAX: usize = 64;

/// Capabilities discovered via tiered `io_uring_setup` + `IORING_REGISTER_PROBE`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct UringCapabilities {
    pub(crate) setup_flags: u32,
    pub(crate) has_ext_arg: bool,
    pub(crate) has_read_write_fixed: bool,
    pub(crate) has_shutdown: bool,
}

/// Probes Linux kernel + container seccomp policy for `io_uring` support using
/// tiered setup flags (`SINGLE_ISSUER | DEFER_TASKRUN` -> `COOP_TASKRUN` -> `0`)
/// and verifies core opcodes via `IORING_REGISTER_PROBE`.
pub(crate) fn probe_io_uring_capabilities() -> io::Result<UringCapabilities> {
    let (fd, params) = setup_ring_tiered(16, 32)?;
    let probe_res = probe_opcodes(fd, &params);
    // SAFETY: Closing temporary probe ring fd immediately.
    unsafe {
        libc::close(fd);
    }
    probe_res
}

fn setup_ring_tiered(sq_entries: u32, cq_entries: u32) -> io::Result<(i32, IoUringParams)> {
    // Tier 1: Try modern low-overhead flags first, downgrading cleanly for older kernels (e.g. 5.15 LTS).
    let tiers: &[u32] = &[
        IORING_SETUP_CQSIZE | IORING_SETUP_SINGLE_ISSUER | IORING_SETUP_DEFER_TASKRUN,
        IORING_SETUP_CQSIZE | IORING_SETUP_COOP_TASKRUN,
        IORING_SETUP_CQSIZE,
        0,
    ];

    let mut last_err = None;
    for &flags in tiers {
        let mut params = IoUringParams {
            flags,
            cq_entries: if (flags & IORING_SETUP_CQSIZE) != 0 { cq_entries } else { 0 },
            ..IoUringParams::default()
        };
        // SAFETY: Valid mutable `IoUringParams` out-pointer.
        match unsafe { io_uring_setup(sq_entries, &mut params) } {
            Ok(fd) => return Ok((fd, params)),
            Err(e) => {
                let raw = e.raw_os_error().unwrap_or(0);
                // `EPERM`/`ENOSYS` means seccomp or `kernel.io_uring_disabled` blocked `io_uring` outright.
                if raw == libc::EPERM || raw == libc::ENOSYS {
                    return Err(e);
                }
                last_err = Some(e);
            }
        }
    }
    Err(last_err.unwrap_or_else(|| io::Error::new(io::ErrorKind::Unsupported, "io_uring_setup unavailable")))
}

fn probe_opcodes(fd: i32, params: &IoUringParams) -> io::Result<UringCapabilities> {
    let mut probe = IoUringProbe::default();
    // SAFETY: `probe` holds space for `PROBE_OPS_LEN` opcode entries.
    unsafe {
        io_uring_register(
            fd,
            IORING_REGISTER_PROBE,
            ptr::from_mut(&mut probe).cast::<c_void>(),
            u32::try_from(PROBE_OPS_LEN).expect("PROBE_OPS_LEN fits u32"),
        )?;
    }

    let required = [
        IORING_OP_READ,
        IORING_OP_WRITE,
        IORING_OP_POLL_ADD,
        IORING_OP_ACCEPT,
        IORING_OP_CONNECT,
        IORING_OP_RECV,
        IORING_OP_SEND,
        IORING_OP_SENDMSG,
        IORING_OP_RECVMSG,
        IORING_OP_ASYNC_CANCEL,
    ];
    for op in required {
        if !probe.is_supported(op) {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                format!("kernel io_uring missing required opcode {op}"),
            ));
        }
    }

    Ok(UringCapabilities {
        setup_flags: params.flags,
        has_ext_arg: (params.features & IORING_FEAT_EXT_ARG) != 0,
        has_read_write_fixed: probe.is_supported(IORING_OP_READ_FIXED) && probe.is_supported(IORING_OP_WRITE_FIXED),
        has_shutdown: probe.is_supported(IORING_OP_SHUTDOWN),
    })
}

struct PooledBoxes<T>(Vec<NonNull<T>>);

impl<T> Drop for PooledBoxes<T> {
    fn drop(&mut self) {
        for ptr in self.0.drain(..) {
            // SAFETY: Every pooled pointer came from `Box::leak` with unique ownership.
            drop(unsafe { Box::from_raw(ptr.as_ptr()) });
        }
    }
}

thread_local! {
    static URING_OP_POOL: RefCell<PooledBoxes<UringOpState>> = const { RefCell::new(PooledBoxes(Vec::new())) };
}

/// Optional kernel-referenced scratch structs kept pinned until the CQE arrives.
enum UringExtra {
    Accept {
        addr: Box<libc::sockaddr_in>,
        #[expect(dead_code, reason = "kernel writes peer sockaddr length to this pinned box until CQE arrives")]
        addr_len: Box<libc::socklen_t>,
    },
    Connect {
        _addr: Box<libc::sockaddr_in>,
    },
    Msg {
        addr: Box<libc::sockaddr_in>,
        _iov: Box<libc::iovec>,
        _hdr: Box<libc::msghdr>,
    },
}

#[expect(
    clippy::non_send_fields_in_send_ty,
    reason = "iovec/msghdr raw pointers refer to sibling pinned boxes or MemoryGuard-pinned bytes owned by this op"
)]
// SAFETY: `UringExtra` boxes own plain C POD structs exclusively owned by one in-flight op.
unsafe impl Send for UringExtra {}

struct UringOpState {
    state: AtomicU8,
    refs: AtomicU8,
    result: UnsafeCell<Option<io::Result<u32>>>,
    waker: UnsafeCell<Option<Waker>>,
    guard: UnsafeCell<Option<MemoryGuard>>,
    extra: UnsafeCell<Option<UringExtra>>,
    fd: UnsafeCell<Option<Arc<OwnedSocketFd>>>,
}

// SAFETY: Synchronized via the 4-state `state` atomic protocol and 2-ref `refs` count.
unsafe impl Send for UringOpState {}
// SAFETY: See `Send` impl above.
unsafe impl Sync for UringOpState {}

impl UringOpState {
    #[inline]
    fn acquire(guard: Option<MemoryGuard>, extra: Option<UringExtra>, fd: Option<Arc<OwnedSocketFd>>) -> NonNull<Self> {
        let ptr = URING_OP_POOL
            .try_with(|pool| pool.borrow_mut().0.pop())
            .ok()
            .flatten()
            .unwrap_or_else(|| {
                let boxed = Box::new(Self {
                    state: AtomicU8::new(OP_EMPTY),
                    refs: AtomicU8::new(2),
                    result: UnsafeCell::new(None),
                    waker: UnsafeCell::new(None),
                    guard: UnsafeCell::new(None),
                    extra: UnsafeCell::new(None),
                    fd: UnsafeCell::new(None),
                });
                NonNull::from(Box::leak(boxed))
            });

        // SAFETY: Sole owner after popping from TLS freelist (or fresh allocation).
        let state = unsafe { &mut *ptr.as_ptr() };
        *state.guard.get_mut() = guard;
        *state.extra.get_mut() = extra;
        *state.fd.get_mut() = fd;
        *state.result.get_mut() = None;
        *state.waker.get_mut() = None;
        state.state.store(OP_EMPTY, Ordering::Relaxed);
        state.refs.store(2, Ordering::Release);
        let _ = ptr.as_ptr().expose_provenance();
        ptr
    }

    #[inline]
    unsafe fn recycle_sole_owner(op: NonNull<Self>) {
        // SAFETY: Sole owner of `op`.
        let state = unsafe { &mut *op.as_ptr() };
        // If a cancelled `IORING_OP_ACCEPT` completed with a live fd before being dropped,
        // close that fd so cancelled accepts never leak file descriptors.
        if matches!(state.extra.get_mut(), Some(UringExtra::Accept { .. }))
            && let Some(Ok(accepted_fd)) = state.result.get_mut().take()
        {
            // SAFETY: Unconsumed socket fd returned by completed `IORING_OP_ACCEPT`.
            unsafe {
                libc::close(accepted_fd.cast_signed());
            }
        }
        *state.extra.get_mut() = None;
        *state.guard.get_mut() = None;
        *state.fd.get_mut() = None;
        *state.result.get_mut() = None;
        *state.waker.get_mut() = None;
        let recycled = URING_OP_POOL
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
            // SAFETY: Sole owner of `Box::leak` allocation.
            drop(unsafe { Box::from_raw(op.as_ptr()) });
        }
    }

    #[inline]
    unsafe fn release(op: NonNull<Self>) {
        // SAFETY: Caller holds a live ref keeping `op` valid for `fetch_sub`.
        if unsafe { (*op.as_ptr()).refs.fetch_sub(1, Ordering::AcqRel) } == 1 {
            // SAFETY: Sole owner after final ref drop.
            unsafe {
                Self::recycle_sole_owner(op);
            }
        }
    }

    #[inline]
    fn complete(&self, result: io::Result<u32>) {
        // Release `guard` now that kernel finished touching the payload buffer, while keeping
        // `extra` intact so callers like `accept`/`recv_from` can read back the peer `sockaddr_in`!
        // SAFETY: Completion path holds exclusive ownership until `OP_COMPLETED`.
        unsafe { *self.guard.get() = None };
        // SAFETY: See above.
        unsafe { *self.result.get() = Some(result) };
        let prev = self.state.swap(OP_COMPLETED, Ordering::AcqRel);
        if prev == OP_WAITING {
            // SAFETY: `AcqRel` swap synchronized with `poll()`'s `REGISTERING -> WAITING` CAS.
            if let Some(w) = unsafe { (*self.waker.get()).take() } {
                w.wake();
            }
        }
    }
}

struct UringOpFuture {
    op: Option<NonNull<UringOpState>>,
    engine: Arc<UringEngine>,
}

// SAFETY: `UringOpState` is synchronized via atomic `state` + `refs`; `UringEngine` is `Send + Sync`.
unsafe impl Send for UringOpFuture {}

impl UringOpFuture {
    fn take_extra(&self) -> Option<UringExtra> {
        let op_ptr = self.op?;
        // SAFETY: `self.op` holds one ref keeping `op_ptr` live until released.
        let extra_ptr = unsafe { (*op_ptr.as_ptr()).extra.get() };
        // SAFETY: Only invoked after observing `OP_COMPLETED` with exclusive access to `extra`.
        unsafe { extra_ptr.replace(None) }
    }
}

impl Drop for UringOpFuture {
    fn drop(&mut self) {
        if let Some(op_ptr) = self.op.take() {
            // SAFETY: `self.op` holds one ref keeping `op_ptr` live until `release`.
            let done = unsafe { (*op_ptr.as_ptr()).state.load(Ordering::Acquire) == OP_COMPLETED };
            if !done {
                self.engine.cancel_best_effort(op_ptr.as_ptr().expose_provenance() as u64);
            }
            // SAFETY: Releasing caller's ref; kernel retains its ref + `MemoryGuard` + `extra` until CQE arrives.
            unsafe {
                UringOpState::release(op_ptr);
            }
        }
    }
}

impl Future for UringOpFuture {
    type Output = io::Result<(u32, Option<UringExtra>)>;

    #[inline]
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let op_ptr = self.op.expect("UringOpFuture must not be polled after completion");
        // SAFETY: `self.op` holds one ref keeping `op_ptr` valid.
        let op = unsafe { &*op_ptr.as_ptr() };

        if op.state.load(Ordering::Acquire) == OP_COMPLETED {
            // SAFETY: `Acquire` observed `OP_COMPLETED`.
            let res = unsafe { (*op.result.get()).take().expect("completed io_uring op missing result") };
            let extra = self.take_extra();
            self.op = None;
            // SAFETY: Transferring caller ref out of `self`.
            unsafe {
                UringOpState::release(op_ptr);
            }
            return Poll::Ready(res.map(|n| (n, extra)));
        }

        // Non-blocking opportunistic CQ drain from user space (zero syscalls!).
        if self.engine.try_drain_cq() && op.state.load(Ordering::Acquire) == OP_COMPLETED {
            // SAFETY: `Acquire` observed `OP_COMPLETED`.
            let res = unsafe { (*op.result.get()).take().expect("completed io_uring op missing result") };
            let extra = self.take_extra();
            self.op = None;
            // SAFETY: Transferring caller ref out of `self`.
            unsafe {
                UringOpState::release(op_ptr);
            }
            return Poll::Ready(res.map(|n| (n, extra)));
        }

        loop {
            let cur = op.state.load(Ordering::Acquire);
            if cur == OP_COMPLETED {
                // SAFETY: `Acquire` observed `OP_COMPLETED`.
                let res = unsafe { (*op.result.get()).take().expect("completed io_uring op missing result") };
                let extra = self.take_extra();
                self.op = None;
                // SAFETY: Transferring caller ref out of `self`.
                unsafe {
                    UringOpState::release(op_ptr);
                }
                return Poll::Ready(res.map(|n| (n, extra)));
            }
            if cur == OP_REGISTERING {
                std::hint::spin_loop();
                continue;
            }
            if op
                .state
                .compare_exchange(cur, OP_REGISTERING, Ordering::Acquire, Ordering::Acquire)
                .is_ok()
            {
                // SAFETY: Exclusive writer in `OP_REGISTERING`.
                unsafe {
                    *op.waker.get() = Some(cx.waker().clone());
                }
                if op
                    .state
                    .compare_exchange(OP_REGISTERING, OP_WAITING, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
                {
                    return Poll::Pending;
                }
                // SAFETY: Completion raced while registering waker; we own `waker`, `result`, and `extra`.
                unsafe { *op.waker.get() = None };
                // SAFETY: See above.
                let res = unsafe { (*op.result.get()).take().expect("completed io_uring op missing result") };
                let extra = self.take_extra();
                self.op = None;
                // SAFETY: Transferring caller ref out of `self`.
                unsafe {
                    UringOpState::release(op_ptr);
                }
                return Poll::Ready(res.map(|n| (n, extra)));
            }
        }
    }
}

struct MmapRings {
    ring_fd: i32,
    sq_ring_ptr: *mut u8,
    sq_ring_len: usize,
    cq_ring_ptr: *mut u8,
    cq_ring_len: usize,
    single_mmap: bool,
    sqes_ptr: *mut IoUringSqe,
    sqes_len: usize,

    sq_head: *const AtomicU32,
    sq_tail: *const AtomicU32,
    sq_mask: u32,
    sq_entries: u32,
    sq_array: *mut u32,
    sq_local_tail: u32,
    pending_submits: u32,

    cq_head: *const AtomicU32,
    cq_tail: *const AtomicU32,
    cq_mask: u32,
    cqes: *const IoUringCqe,

    wake_armed: bool,
    timeout_ts: Box<KernelTimespec>,
    in_flight: std::collections::HashSet<usize>,
}

// SAFETY: All accesses to `MmapRings` are serialized under `Mutex<MmapRings>`.
unsafe impl Send for MmapRings {}

impl Drop for MmapRings {
    fn drop(&mut self) {
        if !self.sqes_ptr.is_null() {
            // SAFETY: Unmapping SQE mmap allocated by `MmapRings::new`.
            unsafe {
                libc::munmap(self.sqes_ptr.cast::<c_void>(), self.sqes_len);
            }
        }
        if !self.single_mmap && !self.cq_ring_ptr.is_null() {
            // SAFETY: Unmapping separate CQ ring mmap.
            unsafe {
                libc::munmap(self.cq_ring_ptr.cast::<c_void>(), self.cq_ring_len);
            }
        }
        if !self.sq_ring_ptr.is_null() {
            // SAFETY: Unmapping SQ (or combined SQ+CQ) ring mmap.
            unsafe {
                libc::munmap(self.sq_ring_ptr.cast::<c_void>(), self.sq_ring_len);
            }
        }
        if self.ring_fd >= 0 {
            // SAFETY: Closing owned `io_uring` fd once on drop; after `close(ring_fd)` returns,
            // the kernel can no longer touch user-space buffers or `UringOpState` entries.
            unsafe {
                libc::close(self.ring_fd);
            }
        }
        // Retire any remaining kernel-referenced operations now that `ring_fd` is closed.
        for addr in self.in_flight.drain() {
            let op_ptr: *mut UringOpState = ptr::with_exposed_provenance_mut(addr);
            // SAFETY: Every entry in `in_flight` holds one live kernel ref on `UringOpState`.
            let op = unsafe { NonNull::new_unchecked(op_ptr) };
            // SAFETY: Kernel ref keeps `op` valid through `complete`.
            let op_ref = unsafe { &*op.as_ptr() };
            op_ref.complete(Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "io_uring driver shut down before operation completed",
            )));
            // SAFETY: Releasing retired kernel ref after `close(ring_fd)`.
            unsafe {
                UringOpState::release(op);
            }
        }
    }
}

fn mmap_ring_region(ring_fd: i32, len: usize, offset: i64) -> io::Result<*mut u8> {
    // SAFETY: Mapping an `io_uring` kernel ring region at a kernel-defined ABI offset.
    let raw = unsafe {
        libc::mmap(
            ptr::null_mut(),
            len,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_SHARED | libc::MAP_POPULATE,
            ring_fd,
            offset,
        )
    };
    if raw == libc::MAP_FAILED {
        Err(io::Error::last_os_error())
    } else {
        Ok(raw.cast::<u8>())
    }
}

impl MmapRings {
    fn new(ring_fd: i32, params: &IoUringParams) -> io::Result<Self> {
        let sq_ring_len = (params.sq_off.array as usize) + (params.sq_entries as usize) * size_of::<u32>();
        let cq_ring_len = (params.cq_off.cqes as usize) + (params.cq_entries as usize) * size_of::<IoUringCqe>();
        let single_mmap = (params.features & IORING_FEAT_SINGLE_MMAP) != 0;
        let sq_map_len = if single_mmap { sq_ring_len.max(cq_ring_len) } else { sq_ring_len };

        let sq_ring_ptr = mmap_ring_region(ring_fd, sq_map_len, IORING_OFF_SQ_RING)?;
        let cq_ring_ptr = if single_mmap {
            sq_ring_ptr
        } else {
            match mmap_ring_region(ring_fd, cq_ring_len, IORING_OFF_CQ_RING) {
                Ok(ptr) => ptr,
                Err(e) => {
                    // SAFETY: Cleanup SQ mmap on failure.
                    unsafe {
                        libc::munmap(sq_ring_ptr.cast::<c_void>(), sq_map_len);
                    }
                    return Err(e);
                }
            }
        };

        let sqes_len = (params.sq_entries as usize) * size_of::<IoUringSqe>();
        let sqes_raw = match mmap_ring_region(ring_fd, sqes_len, IORING_OFF_SQES) {
            Ok(ptr) => ptr,
            Err(e) => {
                if !single_mmap {
                    // SAFETY: Cleanup CQ mmap on failure.
                    unsafe {
                        libc::munmap(cq_ring_ptr.cast::<c_void>(), cq_ring_len);
                    }
                }
                // SAFETY: Cleanup SQ mmap on failure.
                unsafe {
                    libc::munmap(sq_ring_ptr.cast::<c_void>(), sq_map_len);
                }
                return Err(e);
            }
        };

        #[expect(
            clippy::cast_ptr_alignment,
            reason = "kernel mmap ring base is page-aligned and io_uring offsets are ABI-aligned"
        )]
        #[expect(
            clippy::multiple_unsafe_ops_per_block,
            reason = "reading kernel-defined mmap offsets from one freshly validated io_uring mapping"
        )]
        // SAFETY: Offsets returned by `io_uring_setup` lie within the page-aligned mapped ring buffers.
        unsafe {
            let sq_head = sq_ring_ptr.add(params.sq_off.head as usize).cast::<AtomicU32>();
            let sq_tail = sq_ring_ptr.add(params.sq_off.tail as usize).cast::<AtomicU32>();
            let sq_mask = *sq_ring_ptr.add(params.sq_off.ring_mask as usize).cast::<u32>();
            let sq_entries = *sq_ring_ptr.add(params.sq_off.ring_entries as usize).cast::<u32>();
            let sq_array = sq_ring_ptr.add(params.sq_off.array as usize).cast::<u32>();

            let cq_head = cq_ring_ptr.add(params.cq_off.head as usize).cast::<AtomicU32>();
            let cq_tail = cq_ring_ptr.add(params.cq_off.tail as usize).cast::<AtomicU32>();
            let cq_mask = *cq_ring_ptr.add(params.cq_off.ring_mask as usize).cast::<u32>();
            let cqes = cq_ring_ptr.add(params.cq_off.cqes as usize).cast::<IoUringCqe>();

            let sq_local_tail = (*sq_tail).load(Ordering::Relaxed);
            Ok(Self {
                ring_fd,
                sq_ring_ptr,
                sq_ring_len: sq_map_len,
                cq_ring_ptr,
                cq_ring_len,
                single_mmap,
                sqes_ptr: sqes_raw.cast::<IoUringSqe>(),
                sqes_len,
                sq_head,
                sq_tail,
                sq_mask,
                sq_entries,
                sq_array,
                sq_local_tail,
                pending_submits: 0,
                cq_head,
                cq_tail,
                cq_mask,
                cqes,
                wake_armed: false,
                timeout_ts: Box::new(KernelTimespec::default()),
                in_flight: std::collections::HashSet::new(),
            })
        }
    }

    /// Pushes one 64-byte SQE into the submission ring without yet calling `io_uring_enter`.
    fn push_sqe(&mut self, sqe: IoUringSqe) -> io::Result<()> {
        // SAFETY: `sq_head` points inside live mmap.
        let head = unsafe { (*self.sq_head).load(Ordering::Acquire) };
        if self.sq_local_tail.wrapping_sub(head) >= self.sq_entries {
            return Err(io::Error::new(io::ErrorKind::WouldBlock, "io_uring submission queue full"));
        }
        let idx = self.sq_local_tail & self.sq_mask;
        // SAFETY: `idx < sq_entries` stays within mapped SQE array.
        let sqe_slot = unsafe { self.sqes_ptr.add(idx as usize) };
        // SAFETY: Exclusive write to unused SQE slot under `Mutex<MmapRings>`.
        unsafe { sqe_slot.write(sqe) };
        // SAFETY: `idx < sq_entries` stays within mapped SQ index array.
        let arr_slot = unsafe { self.sq_array.add(idx as usize) };
        // SAFETY: Exclusive write to SQ index slot under `Mutex<MmapRings>`.
        unsafe { arr_slot.write(idx) };
        self.sq_local_tail = self.sq_local_tail.wrapping_add(1);
        self.pending_submits += 1;
        // SAFETY: Publish new SQ tail with `Release` ordering so kernel sees the written SQE.
        unsafe {
            (*self.sq_tail).store(self.sq_local_tail, Ordering::Release);
        }
        Ok(())
    }

    fn arm_wake_poll(&mut self, wake_fd: i32) {
        if self.wake_armed {
            return;
        }
        let sqe = IoUringSqe {
            opcode: IORING_OP_POLL_ADD,
            fd: wake_fd,
            op_flags: u32::try_from(libc::POLLIN).expect("POLLIN fits u32"),
            user_data: WAKE_USER_DATA,
            ..IoUringSqe::default()
        };
        if self.push_sqe(sqe).is_ok() {
            self.wake_armed = true;
        }
    }

    fn pop_cqes(&mut self, out: &mut [IoUringCqe]) -> usize {
        // SAFETY: `cq_head` and `cq_tail` point inside live CQ mmap.
        let mut head = unsafe { (*self.cq_head).load(Ordering::Relaxed) };
        // SAFETY: Acquire pairs with kernel's Release update to CQ tail.
        let tail = unsafe { (*self.cq_tail).load(Ordering::Acquire) };
        let mut n = 0;
        while head != tail && n < out.len() {
            let idx = (head & self.cq_mask) as usize;
            // SAFETY: `idx <= cq_mask < cq_entries` stays inside mapped CQE array.
            let cqe_ptr = unsafe { self.cqes.add(idx) };
            // SAFETY: `Acquire` on `cq_tail` synchronized kernel's writes to this CQE.
            let cqe = unsafe { *cqe_ptr };
            if !matches!(cqe.user_data, 0 | WAKE_USER_DATA | CANCEL_USER_DATA | TIMEOUT_USER_DATA)
                && let Ok(addr) = usize::try_from(cqe.user_data)
            {
                self.in_flight.remove(&addr);
            }
            out[n] = cqe;
            head = head.wrapping_add(1);
            n += 1;
        }
        if n > 0 {
            // SAFETY: Publish consumed CQ head with `Release` ordering.
            unsafe {
                (*self.cq_head).store(head, Ordering::Release);
            }
        }
        n
    }
}

pub(crate) struct UringEngine {
    ring: Mutex<MmapRings>,
    ring_fd: i32,
    owner_thread: ThreadId,
    single_issuer: bool,
    caps: UringCapabilities,
    wake_fd: i32,
    woken: AtomicBool,
    pub(crate) closed: AtomicBool,
    pub(crate) recv_pool: RecvPool,
    tx_pool: PinnedSlabPool,
    registry: SlabRegistry<u16>,
    buffers_registered: bool,
}

impl std::fmt::Debug for UringEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UringEngine")
            .field("caps", &self.caps)
            .field("buffers_registered", &self.buffers_registered)
            .finish_non_exhaustive()
    }
}

impl Drop for UringEngine {
    fn drop(&mut self) {
        if self.buffers_registered {
            // SAFETY: Unregistering fixed buffers before closing `ring_fd` and unmapping `slab_pool`.
            let _ = unsafe { io_uring_register(self.ring_fd, IORING_UNREGISTER_BUFFERS, ptr::null(), 0) };
        }
        if self.wake_fd >= 0 {
            // SAFETY: Closing owned `eventfd` once on drop.
            unsafe {
                libc::close(self.wake_fd);
            }
        }
    }
}

impl UringEngine {
    pub(crate) fn new(rx_pool: PinnedSlabPool, tx_pool: PinnedSlabPool, owner_thread: ThreadId) -> io::Result<Arc<Self>> {
        let (ring_fd, params) = setup_ring_tiered(RING_SQ_ENTRIES, RING_CQ_ENTRIES)?;
        let caps = match probe_opcodes(ring_fd, &params) {
            Ok(c) => c,
            Err(e) => {
                // SAFETY: Closing ring fd on probe failure.
                unsafe {
                    libc::close(ring_fd);
                }
                return Err(e);
            }
        };

        // SAFETY: Creating non-blocking close-on-exec `eventfd` for driver wakeups.
        let wake_fd = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) };
        if wake_fd < 0 {
            let err = io::Error::last_os_error();
            // SAFETY: Cleanup ring fd on failure.
            unsafe {
                libc::close(ring_fd);
            }
            return Err(err);
        }

        // Tier 3: Try `IORING_REGISTER_BUFFERS` for zero-copy fixed I/O across both RX and TX pools.
        // Gracefully tolerate `ENOMEM` (`RLIMIT_MEMLOCK`) or `EINVAL` by leaving `buffers_registered = false`.
        let registry = SlabRegistry::<u16>::new();
        let mut buffers_registered = false;
        let rx_count = rx_pool.slot_count();
        let tx_count = tx_pool.slot_count();
        if caps.has_read_write_fixed
            && let Some(total) = rx_count.checked_add(tx_count)
            && u16::try_from(total).is_ok()
        {
            let mut iovecs: Vec<libc::iovec> = Vec::with_capacity(total);
            for i in 0..rx_count {
                let idx = u32::try_from(i).expect("slot index fits u32");
                iovecs.push(libc::iovec {
                    iov_base: rx_pool.slot_ptr(idx).as_ptr().cast::<c_void>(),
                    iov_len: rx_pool.slot_size(),
                });
            }
            for i in 0..tx_count {
                let idx = u32::try_from(i).expect("slot index fits u32");
                iovecs.push(libc::iovec {
                    iov_base: tx_pool.slot_ptr(idx).as_ptr().cast::<c_void>(),
                    iov_len: tx_pool.slot_size(),
                });
            }
            // SAFETY: `iovecs` reference live pinned slots inside `rx_pool` and `tx_pool`.
            let reg_res = unsafe {
                io_uring_register(
                    ring_fd,
                    IORING_REGISTER_BUFFERS,
                    iovecs.as_ptr().cast::<c_void>(),
                    u32::try_from(iovecs.len()).expect("slot count fits u32"),
                )
            };
            let tx_base = u16::try_from(rx_count).expect("rx_count fits u16");
            if reg_res.is_ok() && registry.register_pool(&rx_pool, 0).is_some() && registry.register_pool(&tx_pool, tx_base).is_some() {
                buffers_registered = true;
            }
        }

        let mut rings = match MmapRings::new(ring_fd, &params) {
            Ok(r) => r,
            Err(e) => {
                // SAFETY: Closing `wake_fd` on mmap failure.
                unsafe {
                    libc::close(wake_fd);
                }
                // SAFETY: Closing `ring_fd` on mmap failure.
                unsafe {
                    libc::close(ring_fd);
                }
                return Err(e);
            }
        };
        rings.arm_wake_poll(wake_fd);

        let recv_pool = RecvPool::new(rx_pool);
        Ok(Arc::new(Self {
            ring: Mutex::new(rings),
            ring_fd,
            owner_thread,
            single_issuer: (caps.setup_flags & IORING_SETUP_SINGLE_ISSUER) != 0,
            caps,
            wake_fd,
            woken: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            recv_pool,
            tx_pool,
            registry,
            buffers_registered,
        }))
    }

    #[inline]
    pub(crate) fn tx_allocator(&self) -> bytesbuf::alloc::BufferAllocator {
        if self.buffers_registered {
            let block_size = std::num::NonZeroUsize::new(self.tx_pool.slot_size()).expect("slot_size is nonzero");
            bytesbuf::alloc::BufferAllocator::with_preferred_block_size(self.tx_pool.clone(), block_size)
        } else {
            bytesbuf::alloc::BufferAllocator::global()
        }
    }

    pub(crate) fn wake(&self) {
        // Allow wakeup even when `closed` is true so `LinuxDriver::shutdown` reliably
        // wakes a secondary thread blocked in `poll_cycle(None)`; `wake_fd` remains live
        // until `UringEngine::drop` runs after that thread joins.
        if !self.woken.swap(true, Ordering::AcqRel) {
            let one: u64 = 1;
            // SAFETY: Writing 8-byte counter to live non-blocking `eventfd`.
            unsafe {
                let _ = libc::write(self.wake_fd, ptr::from_ref(&one).cast::<c_void>(), size_of::<u64>());
            }
        }
    }

    fn drain_wake_fd(&self) {
        let mut buf: u64 = 0;
        // SAFETY: Draining 8-byte counter from live non-blocking `eventfd`.
        unsafe {
            let _ = libc::read(self.wake_fd, ptr::from_mut(&mut buf).cast::<c_void>(), size_of::<u64>());
        }
        self.woken.store(false, Ordering::Release);
    }

    pub(crate) fn begin_shutdown(&self) {
        // Synchronize `closed = true` with `submit_sqe` under `self.ring.lock()` so no new
        // submissions can publish SQEs after shutdown starts.
        {
            let _ring = self.ring.lock();
            self.closed.store(true, Ordering::Release);
        }
        self.wake();
    }

    pub(crate) fn drain_after_shutdown(&self) {
        // Best-effort cancel and drain any still-in-flight operations while the ring is still live;
        // any stragglers are deterministically retired in `MmapRings::drop` after `close(ring_fd)`.
        let can_enter_here = !self.single_issuer || std::thread::current().id() == self.owner_thread;
        let to_cancel: Vec<u64> = {
            let ring = self.ring.lock();
            ring.in_flight.iter().map(|&a| a as u64).collect()
        };
        if can_enter_here {
            for target in to_cancel {
                let sqe = IoUringSqe {
                    opcode: IORING_OP_ASYNC_CANCEL,
                    addr: target,
                    user_data: CANCEL_USER_DATA,
                    ..IoUringSqe::default()
                };
                let mut ring = self.ring.lock();
                if ring.push_sqe(sqe).is_ok() && ring.pending_submits > 0 {
                    // SAFETY: Live `io_uring` fd on owner thread; submitting cancel SQE.
                    if let Ok(n) = unsafe { io_uring_enter(ring.ring_fd, ring.pending_submits, 0, 0) } {
                        ring.pending_submits = ring.pending_submits.saturating_sub(n);
                    }
                }
            }
            for _ in 0..8 {
                let empty = self.ring.lock().in_flight.is_empty();
                if empty {
                    break;
                }
                let _ = self.poll_cycle(Some(Duration::from_millis(5)));
            }
        } else {
            let _ = self.try_drain_cq();
        }
    }

    fn submit_sqe(
        self: &Arc<Self>,
        mut sqe: IoUringSqe,
        guard: Option<MemoryGuard>,
        extra: Option<UringExtra>,
        fd: Option<Arc<OwnedSocketFd>>,
    ) -> io::Result<UringOpFuture> {
        let op = UringOpState::acquire(guard, extra, fd);
        let op_addr = op.as_ptr().expose_provenance();
        sqe.user_data = op_addr as u64;

        let can_enter_here = !self.single_issuer || std::thread::current().id() == self.owner_thread;
        let mut enter_err: Option<io::Error> = None;
        {
            let mut ring = self.ring.lock();
            if self.closed.load(Ordering::Acquire) {
                drop(ring);
                // SAFETY: Submission rejected before entering the SQ ring; sole owner recycles `op`.
                unsafe {
                    UringOpState::recycle_sole_owner(op);
                }
                return Err(io::Error::new(io::ErrorKind::BrokenPipe, "io_uring driver is shut down"));
            }
            if let Err(e) = ring.push_sqe(sqe) {
                drop(ring);
                // SAFETY: `push_sqe` rejected the entry before publishing it; we are sole owner of `op`.
                unsafe {
                    UringOpState::recycle_sole_owner(op);
                }
                return Err(e);
            }
            ring.in_flight.insert(op_addr);
            // From this point on, `op` is published in the kernel SQ ring and MUST NOT be recycled
            // immediately if `io_uring_enter` fails — retain its kernel ref + guard until completed!
            if can_enter_here {
                let pending = ring.pending_submits;
                if pending > 0 {
                    // SAFETY: Live `io_uring` fd; submitting pending SQEs non-blockingly.
                    match unsafe { io_uring_enter(ring.ring_fd, pending, 0, 0) } {
                        Ok(n) => {
                            ring.pending_submits = ring.pending_submits.saturating_sub(n);
                        }
                        Err(e) => {
                            let raw = e.raw_os_error().unwrap_or(0);
                            if raw != libc::EINTR && raw != libc::EAGAIN {
                                enter_err = Some(e);
                            }
                        }
                    }
                }
            }
        }

        if let Some(e) = enter_err {
            // Request cancellation and release ONLY the caller's reference so the kernel reference
            // keeps `op` and its `MemoryGuard` alive if a later `io_uring_enter` flushes the ring.
            self.cancel_best_effort(op.as_ptr().expose_provenance() as u64);
            // SAFETY: Dropping caller ref only; kernel ref stays active until CQE or ring teardown.
            unsafe {
                UringOpState::release(op);
            }
            return Err(e);
        }

        if !can_enter_here {
            // Cross-worker submit under `SINGLE_ISSUER`: wake owner thread to flush SQEs.
            self.wake();
        }

        Ok(UringOpFuture {
            op: Some(op),
            engine: Arc::clone(self),
        })
    }

    fn cancel_best_effort(&self, target_user_data: u64) {
        let sqe = IoUringSqe {
            opcode: IORING_OP_ASYNC_CANCEL,
            addr: target_user_data,
            user_data: CANCEL_USER_DATA,
            ..IoUringSqe::default()
        };
        let can_enter_here = !self.single_issuer || std::thread::current().id() == self.owner_thread;
        let mut ring = self.ring.lock();
        if ring.push_sqe(sqe).is_ok() {
            if can_enter_here {
                let pending = ring.pending_submits;
                if pending > 0 {
                    // SAFETY: Best-effort non-blocking submit of `IORING_OP_ASYNC_CANCEL`.
                    if let Ok(n) = unsafe { io_uring_enter(ring.ring_fd, pending, 0, 0) } {
                        ring.pending_submits = ring.pending_submits.saturating_sub(n);
                    }
                }
            } else {
                drop(ring);
                self.wake();
            }
        }
    }

    pub(crate) fn try_drain_cq(&self) -> bool {
        let mut batch = [IoUringCqe::default(); 64];
        let count = {
            let Some(mut ring) = self.ring.try_lock() else {
                return false;
            };
            ring.pop_cqes(&mut batch)
        };
        if count > 0 {
            self.dispatch_cqes(&batch[..count]);
            true
        } else {
            false
        }
    }

    /// Runs one driver wait/drain cycle on the owning driver thread.
    pub(crate) fn poll_cycle(&self, max_wait: Option<Duration>) -> io::Result<bool> {
        let (pending, fd, timeout_ts_ptr) = {
            let mut ring = self.ring.lock();
            ring.arm_wake_poll(self.wake_fd);
            let ts_ptr = if let Some(dur) = max_wait
                && !dur.is_zero()
                && !self.caps.has_ext_arg
            {
                ring.timeout_ts.tv_sec = i64::try_from(dur.as_secs()).unwrap_or(i64::MAX);
                ring.timeout_ts.tv_nsec = i64::from(dur.subsec_nanos());
                let ptr = ptr::from_ref(&*ring.timeout_ts) as u64;
                let sqe = IoUringSqe {
                    opcode: IORING_OP_TIMEOUT,
                    addr: ptr,
                    len: 1,
                    user_data: TIMEOUT_USER_DATA,
                    ..IoUringSqe::default()
                };
                let _ = ring.push_sqe(sqe);
                Some(ptr)
            } else {
                None
            };
            // Keep `ring.pending_submits` intact until `io_uring_enter` reports how many SQEs
            // were actually consumed so EINTR/EAGAIN or short submissions never strand SQEs.
            (ring.pending_submits, ring.ring_fd, ts_ptr)
        };
        let _ = timeout_ts_ptr;

        let wait_res = match max_wait {
            Some(dur) if dur.is_zero() => {
                // Non-blocking submit + GETEVENTS flush.
                // SAFETY: Live `io_uring` fd.
                unsafe { io_uring_enter(fd, pending, 0, IORING_ENTER_GETEVENTS) }
            }
            Some(dur) if self.caps.has_ext_arg => {
                let ts = KernelTimespec {
                    tv_sec: i64::try_from(dur.as_secs()).unwrap_or(i64::MAX),
                    tv_nsec: i64::from(dur.subsec_nanos()),
                };
                let arg = IoUringGetEventsArg {
                    sigmask: 0,
                    sigmask_sz: 0,
                    pad: 0,
                    ts: ptr::from_ref(&ts) as u64,
                };
                // SAFETY: `ts` and `arg` live for the duration of the syscall.
                unsafe { io_uring_enter_ext(fd, pending, 1, IORING_ENTER_GETEVENTS, &arg) }
            }
            _ => {
                // Wait indefinitely until an I/O CQE or `wake_fd` event arrives.
                // SAFETY: Live `io_uring` fd.
                unsafe { io_uring_enter(fd, pending, 1, IORING_ENTER_GETEVENTS) }
            }
        };

        match wait_res {
            Ok(submitted) => {
                if submitted > 0 {
                    let mut ring = self.ring.lock();
                    ring.pending_submits = ring.pending_submits.saturating_sub(submitted);
                }
            }
            Err(e) => {
                let raw = e.raw_os_error().unwrap_or(0);
                if raw != libc::ETIME && raw != libc::EINTR && raw != libc::EAGAIN {
                    return Err(e);
                }
            }
        }

        let mut batch = [IoUringCqe::default(); 64];
        let mut woke_any = false;
        loop {
            let count = {
                let mut ring = self.ring.lock();
                ring.pop_cqes(&mut batch)
            };
            if count > 0 && self.dispatch_cqes(&batch[..count]) {
                woke_any = true;
            }
            if count < batch.len() {
                break;
            }
        }
        Ok(woke_any)
    }

    fn dispatch_cqes(&self, cqes: &[IoUringCqe]) -> bool {
        let mut woke_any = false;
        let mut rearm_wake = false;
        for cqe in cqes {
            match cqe.user_data {
                WAKE_USER_DATA => {
                    self.drain_wake_fd();
                    rearm_wake = true;
                }
                0 | CANCEL_USER_DATA | TIMEOUT_USER_DATA => {}
                ptr_u64 => {
                    let addr = usize::try_from(ptr_u64).expect("64-bit user_data fits usize");
                    let op_ptr: *mut UringOpState = ptr::with_exposed_provenance_mut(addr);
                    // SAFETY: Every submitted op passed a live `NonNull<UringOpState>` holding one kernel ref.
                    let op = unsafe { NonNull::new_unchecked(op_ptr) };
                    let res = if cqe.res >= 0 {
                        Ok(cqe.res.cast_unsigned())
                    } else {
                        Err(io::Error::from_raw_os_error(-cqe.res))
                    };
                    // SAFETY: Kernel ref keeps `op` valid through `complete`.
                    let op_ref = unsafe { &*op.as_ptr() };
                    op_ref.complete(res);
                    // SAFETY: Releasing kernel ref immediately after completion.
                    unsafe {
                        UringOpState::release(op);
                    }
                    woke_any = true;
                }
            }
        }
        if rearm_wake {
            let mut ring = self.ring.lock();
            ring.wake_armed = false;
            ring.arm_wake_poll(self.wake_fd);
        }
        woke_any
    }

    fn fixed_buf_index(&self, ptr: *const u8, len: usize) -> Option<u16> {
        if !self.buffers_registered {
            return None;
        }
        let m = self.registry.lookup(ptr, len)?;
        if m.first_slot == m.last_slot {
            m.meta.checked_add(u16::try_from(m.first_slot).ok()?)
        } else {
            None
        }
    }
}

fn to_sockaddr_in(addr: SocketAddr) -> io::Result<libc::sockaddr_in> {
    match addr {
        SocketAddr::V4(v4) => Ok(libc::sockaddr_in {
            sin_family: u16::try_from(libc::AF_INET).expect("AF_INET fits u16"),
            sin_port: v4.port().to_be(),
            sin_addr: libc::in_addr {
                s_addr: u32::from_ne_bytes(v4.ip().octets()),
            },
            sin_zero: [0; 8],
        }),
        SocketAddr::V6(_) => Err(io::Error::new(io::ErrorKind::AddrNotAvailable, "IPv6 address support not enabled")),
    }
}

fn from_sockaddr_in(raw: &libc::sockaddr_in) -> SocketAddr {
    let octets = raw.sin_addr.s_addr.to_ne_bytes();
    SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::from(octets), u16::from_be(raw.sin_port)))
}

fn socket_local_addr(fd: i32) -> io::Result<SocketAddr> {
    // SAFETY: `sockaddr_in` is plain C POD valid when zeroed.
    let mut raw: libc::sockaddr_in = unsafe { std::mem::zeroed() };
    let mut len = u32::try_from(size_of::<libc::sockaddr_in>()).expect("sockaddr_in fits u32");
    // SAFETY: Live IPv4 socket fd.
    if unsafe { libc::getsockname(fd, ptr::from_mut(&mut raw).cast::<libc::sockaddr>(), &raw mut len) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(from_sockaddr_in(&raw))
}

fn socket_peer_addr(fd: i32) -> io::Result<SocketAddr> {
    // SAFETY: `sockaddr_in` is plain C POD valid when zeroed.
    let mut raw: libc::sockaddr_in = unsafe { std::mem::zeroed() };
    let mut len = u32::try_from(size_of::<libc::sockaddr_in>()).expect("sockaddr_in fits u32");
    // SAFETY: Live connected IPv4 socket fd.
    if unsafe { libc::getpeername(fd, ptr::from_mut(&mut raw).cast::<libc::sockaddr>(), &raw mut len) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(from_sockaddr_in(&raw))
}

fn set_tcp_nodelay(fd: i32, nodelay: bool) -> io::Result<()> {
    let val: libc::c_int = i32::from(nodelay);
    // SAFETY: Setting standard `TCP_NODELAY` sockopt on live TCP socket.
    if unsafe {
        libc::setsockopt(
            fd,
            libc::IPPROTO_TCP,
            libc::TCP_NODELAY,
            ptr::from_ref(&val).cast::<c_void>(),
            u32::try_from(size_of::<libc::c_int>()).expect("c_int fits u32"),
        )
    } < 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn set_so_linger_zero(fd: i32) -> io::Result<()> {
    let linger = libc::linger { l_onoff: 1, l_linger: 0 };
    // SAFETY: Setting standard `SO_LINGER` sockopt on live socket.
    if unsafe {
        libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_LINGER,
            ptr::from_ref(&linger).cast::<c_void>(),
            u32::try_from(size_of::<libc::linger>()).expect("linger fits u32"),
        )
    } < 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[derive(Debug)]
struct OwnedSocketFd(i32);

impl Drop for OwnedSocketFd {
    fn drop(&mut self) {
        if self.0 >= 0 {
            // SAFETY: Closing owned socket fd once when last Arc ref drops.
            unsafe {
                libc::close(self.0);
            }
        }
    }
}

#[derive(Debug)]
pub(crate) struct UringTcpListener {
    engine: Arc<UringEngine>,
    fd: Arc<OwnedSocketFd>,
    recv_pool: Option<RecvPool>,
}

impl UringTcpListener {
    pub(crate) fn bind(engine: Arc<UringEngine>, addr: SocketAddr, recv_pool: Option<RecvPool>) -> io::Result<Self> {
        // SAFETY: Creating IPv4 TCP socket with `SOCK_CLOEXEC`.
        let raw = unsafe { libc::socket(libc::AF_INET, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0) };
        if raw < 0 {
            return Err(io::Error::last_os_error());
        }
        let fd = Arc::new(OwnedSocketFd(raw));
        let one: libc::c_int = 1;
        // SAFETY: Enabling `SO_REUSEADDR` on fresh listening socket.
        let _ = unsafe {
            libc::setsockopt(
                fd.0,
                libc::SOL_SOCKET,
                libc::SO_REUSEADDR,
                ptr::from_ref(&one).cast::<c_void>(),
                u32::try_from(size_of::<libc::c_int>()).expect("c_int fits u32"),
            )
        };
        let sa = to_sockaddr_in(addr)?;
        // SAFETY: Binding socket to valid `sockaddr_in`.
        if unsafe {
            libc::bind(
                fd.0,
                ptr::from_ref(&sa).cast::<libc::sockaddr>(),
                u32::try_from(size_of::<libc::sockaddr_in>()).expect("sockaddr_in fits u32"),
            )
        } < 0
        {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: Starting listen queue on bound TCP socket.
        if unsafe { libc::listen(fd.0, 1024) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { engine, fd, recv_pool })
    }

    pub(crate) fn local_addr(&self) -> io::Result<SocketAddr> {
        socket_local_addr(self.fd.0)
    }

    pub(crate) async fn accept(&self) -> io::Result<(UringTcpStream, SocketAddr)> {
        // SAFETY: `sockaddr_in` is valid when zeroed.
        let mut addr = Box::new(unsafe { std::mem::zeroed::<libc::sockaddr_in>() });
        let mut addr_len = Box::new(u32::try_from(size_of::<libc::sockaddr_in>()).expect("sockaddr_in fits u32"));
        let sqe = IoUringSqe {
            opcode: IORING_OP_ACCEPT,
            fd: self.fd.0,
            addr: ptr::from_mut(&mut *addr) as u64,
            off: ptr::from_mut(&mut *addr_len) as u64,
            op_flags: u32::try_from(libc::SOCK_CLOEXEC).expect("SOCK_CLOEXEC fits u32"),
            ..IoUringSqe::default()
        };
        let fut = self
            .engine
            .submit_sqe(sqe, None, Some(UringExtra::Accept { addr, addr_len }), Some(Arc::clone(&self.fd)))?;
        let (accepted_u32, extra) = fut.await?;
        let peer = match extra {
            Some(UringExtra::Accept { addr, .. }) => from_sockaddr_in(&addr),
            _ => socket_peer_addr(accepted_u32.cast_signed())?,
        };
        let stream = UringTcpStream {
            engine: Arc::clone(&self.engine),
            fd: Arc::new(OwnedSocketFd(accepted_u32.cast_signed())),
            recv_pool: self.recv_pool.clone().unwrap_or_else(|| self.engine.recv_pool.clone()),
        };
        Ok((stream, peer))
    }
}

#[derive(Debug)]
pub(crate) struct UringTcpStream {
    engine: Arc<UringEngine>,
    fd: Arc<OwnedSocketFd>,
    recv_pool: RecvPool,
}

impl UringTcpStream {
    pub(crate) async fn connect(engine: Arc<UringEngine>, addr: SocketAddr, recv_pool: Option<RecvPool>) -> io::Result<Self> {
        // SAFETY: Creating IPv4 TCP socket with `SOCK_CLOEXEC`.
        let raw = unsafe { libc::socket(libc::AF_INET, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0) };
        if raw < 0 {
            return Err(io::Error::last_os_error());
        }
        let fd = Arc::new(OwnedSocketFd(raw));
        let sa = Box::new(to_sockaddr_in(addr)?);
        let sqe = IoUringSqe {
            opcode: IORING_OP_CONNECT,
            fd: fd.0,
            addr: ptr::from_ref(&*sa) as u64,
            off: size_of::<libc::sockaddr_in>() as u64,
            ..IoUringSqe::default()
        };
        let fut = engine.submit_sqe(sqe, None, Some(UringExtra::Connect { _addr: sa }), Some(Arc::clone(&fd)))?;
        let _ = fut.await?;
        Ok(Self {
            recv_pool: recv_pool.unwrap_or_else(|| engine.recv_pool.clone()),
            engine,
            fd,
        })
    }

    #[inline]
    pub(crate) fn tx_allocator(&self) -> bytesbuf::alloc::BufferAllocator {
        self.engine.tx_allocator()
    }

    pub(crate) fn set_nodelay(&self, nodelay: bool) -> io::Result<()> {
        set_tcp_nodelay(self.fd.0, nodelay)
    }

    pub(crate) fn set_linger_zero(&self) -> io::Result<()> {
        set_so_linger_zero(self.fd.0)
    }

    pub(crate) fn peer_addr(&self) -> io::Result<SocketAddr> {
        socket_peer_addr(self.fd.0)
    }

    pub(crate) fn local_addr(&self) -> io::Result<SocketAddr> {
        socket_local_addr(self.fd.0)
    }

    pub(crate) async fn shutdown(&self) -> io::Result<()> {
        shutdown_fd(&self.engine, &self.fd).await
    }

    pub(crate) fn shutdown_write(&self) -> io::Result<()> {
        // SAFETY: Shutting down write half of live socket fd.
        if unsafe { libc::shutdown(self.fd.0, libc::SHUT_WR) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub(crate) fn into_split(self) -> (UringTcpReadHalf, UringTcpWriteHalf) {
        (
            UringTcpReadHalf {
                engine: Arc::clone(&self.engine),
                fd: Arc::clone(&self.fd),
                recv_pool: self.recv_pool,
            },
            UringTcpWriteHalf {
                engine: self.engine,
                fd: self.fd,
            },
        )
    }

    pub(crate) async fn read_at_most_into<A: Allocator + Clone + Send + 'static>(
        &self,
        len: usize,
        into: BytesBuf<A>,
    ) -> io::Result<(usize, BytesBuf<A>)> {
        uring_recv_into(&self.engine, &self.fd, len, into).await
    }

    pub(crate) async fn read_into<A: Allocator + Clone + Send + 'static>(&self, mut into: BytesBuf<A>) -> io::Result<(usize, BytesBuf<A>)> {
        if into.remaining_capacity() == 0 {
            into.reserve(DEFAULT_READ_CHUNK_SIZE);
        }
        let max_len = into.remaining_capacity();
        uring_recv_into(&self.engine, &self.fd, max_len, into).await
    }

    pub(crate) async fn read(&self) -> io::Result<BytesBuf> {
        uring_recv_any(&self.engine, &self.fd, &self.recv_pool).await
    }

    pub(crate) async fn write(&self, data: BytesView) -> io::Result<()> {
        uring_send_all(&self.engine, &self.fd, data).await
    }
}

#[derive(Debug)]
pub(crate) struct UringTcpReadHalf {
    engine: Arc<UringEngine>,
    fd: Arc<OwnedSocketFd>,
    recv_pool: RecvPool,
}

impl UringTcpReadHalf {
    pub(crate) fn into_concurrent(self, _in_flight: usize) -> UringConcurrentReader {
        // Independent unlinked `IORING_OP_RECV` SQEs on a TCP stream socket can consume bytes
        // out of order; serialize to 1 in-flight receive to uphold `ConcurrentReader`'s strict
        // stream ordering contract across all Linux kernels.
        UringConcurrentReader {
            engine: self.engine,
            fd: self.fd,
            recv_pool: self.recv_pool,
            max_in_flight: 1,
            pending: VecDeque::with_capacity(1),
            eof: false,
        }
    }

    pub(crate) async fn read_at_most_into<A: Allocator + Clone + Send + 'static>(
        &self,
        len: usize,
        into: BytesBuf<A>,
    ) -> io::Result<(usize, BytesBuf<A>)> {
        uring_recv_into(&self.engine, &self.fd, len, into).await
    }

    pub(crate) async fn read_into<A: Allocator + Clone + Send + 'static>(&self, mut into: BytesBuf<A>) -> io::Result<(usize, BytesBuf<A>)> {
        if into.remaining_capacity() == 0 {
            into.reserve(DEFAULT_READ_CHUNK_SIZE);
        }
        let max_len = into.remaining_capacity();
        uring_recv_into(&self.engine, &self.fd, max_len, into).await
    }

    pub(crate) async fn read(&self) -> io::Result<BytesBuf> {
        uring_recv_any(&self.engine, &self.fd, &self.recv_pool).await
    }
}

#[derive(Debug)]
pub(crate) struct UringTcpWriteHalf {
    engine: Arc<UringEngine>,
    fd: Arc<OwnedSocketFd>,
}

impl UringTcpWriteHalf {
    #[inline]
    pub(crate) fn tx_allocator(&self) -> bytesbuf::alloc::BufferAllocator {
        self.engine.tx_allocator()
    }

    pub(crate) async fn shutdown(&self) -> io::Result<()> {
        shutdown_fd(&self.engine, &self.fd).await
    }

    pub(crate) fn shutdown_write(&self) -> io::Result<()> {
        // SAFETY: Shutting down write half of live socket fd.
        if unsafe { libc::shutdown(self.fd.0, libc::SHUT_WR) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub(crate) async fn write(&self, data: BytesView) -> io::Result<()> {
        uring_send_all(&self.engine, &self.fd, data).await
    }
}

struct PendingUringRecv {
    buf: BytesBuf,
    fut: UringOpFuture,
}

pub(crate) struct UringConcurrentReader {
    engine: Arc<UringEngine>,
    fd: Arc<OwnedSocketFd>,
    recv_pool: RecvPool,
    max_in_flight: usize,
    pending: VecDeque<PendingUringRecv>,
    eof: bool,
}

impl std::fmt::Debug for UringConcurrentReader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UringConcurrentReader")
            .field("max_in_flight", &self.max_in_flight)
            .field("queued", &self.pending.len())
            .field("eof", &self.eof)
            .finish_non_exhaustive()
    }
}

impl UringConcurrentReader {
    fn post_one(&mut self) -> io::Result<()> {
        let mut buf = self
            .recv_pool
            .try_acquire_buf()
            .unwrap_or_else(|| BytesBuf::with_capacity(DEFAULT_READ_CHUNK_SIZE));
        let (ptr, cap) = {
            let unfilled = buf.first_unfilled_slice();
            (unfilled.as_mut_ptr().cast::<u8>(), unfilled.len())
        };
        let sqe = IoUringSqe {
            opcode: IORING_OP_RECV,
            fd: self.fd.0,
            addr: ptr.expose_provenance() as u64,
            len: u32::try_from(cap).unwrap_or(u32::MAX),
            ..IoUringSqe::default()
        };
        let fut = self
            .engine
            .submit_sqe(sqe, Some(buf.extend_lifetime()), None, Some(Arc::clone(&self.fd)))?;
        self.pending.push_back(PendingUringRecv { buf, fut });
        Ok(())
    }

    pub(crate) async fn read_next(&mut self) -> io::Result<BytesBuf> {
        if self.eof {
            return Ok(BytesBuf::new());
        }
        while self.pending.len() < self.max_in_flight {
            if let Err(e) = self.post_one() {
                if self.pending.is_empty() {
                    return Err(e);
                }
                break;
            }
        }
        if self.pending.is_empty() {
            return Ok(BytesBuf::new());
        }
        // Poll the front entry IN PLACE so canceling or dropping this future leaves the
        // in-flight `IORING_OP_RECV` and its buffer intact at the head of `self.pending`.
        let res = {
            let front = self.pending.front_mut().expect("pending ensured non-empty above");
            (&mut front.fut).await
        };
        // Remove the front entry immediately after completion (Ok or Err) so a consumed
        // future is never polled again.
        let mut item = self.pending.pop_front().expect("front checked Some above");
        let (n, _) = res?;
        let n_usize = n as usize;
        if n_usize == 0 {
            self.eof = true;
            self.pending.clear();
            return Ok(BytesBuf::new());
        }
        // SAFETY: Kernel `IORING_OP_RECV` initialized `n_usize` bytes in `item.buf`.
        unsafe {
            item.buf.advance(n_usize);
        }
        if !self.eof {
            let _ = self.post_one();
        }
        Ok(item.buf)
    }
}

async fn shutdown_fd(engine: &Arc<UringEngine>, fd: &Arc<OwnedSocketFd>) -> io::Result<()> {
    if engine.caps.has_shutdown {
        let sqe = IoUringSqe {
            opcode: IORING_OP_SHUTDOWN,
            fd: fd.0,
            len: u32::try_from(libc::SHUT_WR).expect("SHUT_WR fits u32"),
            ..IoUringSqe::default()
        };
        let fut = engine.submit_sqe(sqe, None, None, Some(Arc::clone(fd)))?;
        let _ = fut.await?;
    } else {
        // SAFETY: Fallback synchronous shutdown on kernels < 5.11.
        if unsafe { libc::shutdown(fd.0, libc::SHUT_WR) } < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

async fn uring_recv_into<A: Allocator + Clone + Send + 'static>(
    engine: &Arc<UringEngine>,
    fd: &Arc<OwnedSocketFd>,
    len: usize,
    mut into: BytesBuf<A>,
) -> io::Result<(usize, BytesBuf<A>)> {
    if len == 0 {
        return Ok((0, into));
    }
    if into.remaining_capacity() == 0 {
        into.reserve(len.min(DEFAULT_READ_CHUNK_SIZE));
    }
    let fut = {
        let (ptr, cap) = {
            let unfilled = into.first_unfilled_slice();
            (unfilled.as_mut_ptr().cast::<u8>(), unfilled.len().min(len))
        };
        let sqe = IoUringSqe {
            opcode: IORING_OP_RECV,
            fd: fd.0,
            addr: ptr.expose_provenance() as u64,
            len: u32::try_from(cap).unwrap_or(u32::MAX),
            ..IoUringSqe::default()
        };
        engine.submit_sqe(sqe, Some(into.extend_lifetime()), None, Some(Arc::clone(fd)))?
    };
    let (n, _) = fut.await?;
    let n_usize = n as usize;
    // SAFETY: Kernel `IORING_OP_RECV` initialized `n_usize` bytes in `into`.
    unsafe {
        into.advance(n_usize);
    }
    Ok((n_usize, into))
}

async fn uring_recv_any(engine: &Arc<UringEngine>, fd: &Arc<OwnedSocketFd>, recv_pool: &RecvPool) -> io::Result<BytesBuf> {
    let buf = recv_pool
        .try_acquire_buf()
        .unwrap_or_else(|| BytesBuf::with_capacity(DEFAULT_READ_CHUNK_SIZE));
    let cap = buf.remaining_capacity();
    let (_, buf) = uring_recv_into(engine, fd, cap, buf).await?;
    Ok(buf)
}

async fn uring_send_all(engine: &Arc<UringEngine>, fd: &Arc<OwnedSocketFd>, data: BytesView) -> io::Result<()> {
    let segments: SmallVec<[(usize, usize); 4]> = data
        .slices()
        .filter(|s| !s.is_empty())
        .map(|s| (s.as_ptr().expose_provenance(), s.len()))
        .collect();
    for (addr, len) in segments {
        let mut sent = 0usize;
        while sent < len {
            let chunk_len = (len - sent).min(u32::MAX as usize);
            let sqe = IoUringSqe {
                opcode: IORING_OP_SEND,
                fd: fd.0,
                addr: (addr + sent) as u64,
                len: u32::try_from(chunk_len).expect("clamped to u32::MAX"),
                op_flags: u32::try_from(libc::MSG_NOSIGNAL).expect("MSG_NOSIGNAL fits u32"),
                ..IoUringSqe::default()
            };
            let fut = engine.submit_sqe(sqe, Some(data.extend_lifetime()), None, Some(Arc::clone(fd)))?;
            let (n, _) = fut.await?;
            if n == 0 {
                return Err(io::Error::new(io::ErrorKind::WriteZero, "io_uring send returned 0"));
            }
            sent += n as usize;
        }
    }
    Ok(())
}

#[derive(Debug)]
pub(crate) struct UringUdpSocket {
    engine: Arc<UringEngine>,
    fd: Arc<OwnedSocketFd>,
    recv_pool: RecvPool,
}

impl UringUdpSocket {
    pub(crate) fn bind(engine: Arc<UringEngine>, addr: SocketAddr, recv_pool: Option<RecvPool>) -> io::Result<Self> {
        // SAFETY: Creating IPv4 UDP socket with `SOCK_CLOEXEC`.
        let raw = unsafe { libc::socket(libc::AF_INET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0) };
        if raw < 0 {
            return Err(io::Error::last_os_error());
        }
        let fd = Arc::new(OwnedSocketFd(raw));
        let sa = to_sockaddr_in(addr)?;
        // SAFETY: Binding UDP socket to valid `sockaddr_in`.
        if unsafe {
            libc::bind(
                fd.0,
                ptr::from_ref(&sa).cast::<libc::sockaddr>(),
                u32::try_from(size_of::<libc::sockaddr_in>()).expect("sockaddr_in fits u32"),
            )
        } < 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            recv_pool: recv_pool.unwrap_or_else(|| engine.recv_pool.clone()),
            engine,
            fd,
        })
    }

    #[inline]
    pub(crate) fn tx_allocator(&self) -> bytesbuf::alloc::BufferAllocator {
        self.engine.tx_allocator()
    }

    pub(crate) fn local_addr(&self) -> io::Result<SocketAddr> {
        socket_local_addr(self.fd.0)
    }

    pub(crate) async fn send_to(&self, data: BytesView, target: SocketAddr) -> io::Result<usize> {
        let mut owned_contig = None;
        let (ptr, len, guard) = if data.slices().len() <= 1 {
            let s = data.first_slice();
            (s.as_ptr(), s.len(), data.extend_lifetime())
        } else {
            let mut flat = BytesBuf::with_capacity(data.len());
            for s in data.slices() {
                flat.put_slice(s);
            }
            let view = flat.into_view();
            let s = view.first_slice();
            let ptr = s.as_ptr();
            let len = s.len();
            let g = view.extend_lifetime();
            owned_contig = Some(view);
            (ptr, len, g)
        };
        let _keep = owned_contig;

        let mut addr = Box::new(to_sockaddr_in(target)?);
        let mut iov = Box::new(libc::iovec {
            iov_base: ptr.cast_mut().cast::<c_void>(),
            iov_len: len,
        });
        // SAFETY: `msghdr` is plain C POD valid when zeroed.
        let mut hdr = Box::new(unsafe { std::mem::zeroed::<libc::msghdr>() });
        hdr.msg_name = ptr::from_mut(&mut *addr).cast::<c_void>();
        hdr.msg_namelen = u32::try_from(size_of::<libc::sockaddr_in>()).expect("sockaddr_in fits u32");
        hdr.msg_iov = ptr::from_mut(&mut *iov);
        hdr.msg_iovlen = 1;

        let sqe = IoUringSqe {
            opcode: IORING_OP_SENDMSG,
            fd: self.fd.0,
            addr: ptr::from_ref(&*hdr) as u64,
            len: 1,
            op_flags: u32::try_from(libc::MSG_NOSIGNAL).expect("MSG_NOSIGNAL fits u32"),
            ..IoUringSqe::default()
        };
        let fut = self.engine.submit_sqe(
            sqe,
            Some(guard),
            Some(UringExtra::Msg {
                addr,
                _iov: iov,
                _hdr: hdr,
            }),
            Some(Arc::clone(&self.fd)),
        )?;
        let (n, _) = fut.await?;
        Ok(n as usize)
    }

    pub(crate) async fn recv_from(&self) -> io::Result<(BytesView, SocketAddr)> {
        let buf = self
            .recv_pool
            .try_acquire_buf()
            .unwrap_or_else(|| BytesBuf::with_capacity(DEFAULT_READ_CHUNK_SIZE));
        let cap = buf.remaining_capacity();
        let (_, peer, buf) = self.recv_from_into(buf, cap).await?;
        Ok((buf.into_view(), peer))
    }

    pub(crate) async fn recv_from_into<A: Allocator + Clone + Send + 'static>(
        &self,
        mut into: BytesBuf<A>,
        max_len: usize,
    ) -> io::Result<(usize, SocketAddr, BytesBuf<A>)> {
        // Ensure a contiguous writable span of at least `max_len` bytes so fragmented buffers
        // never silently truncate an incoming datagram.
        if max_len > 0 && into.first_unfilled_slice().len() < max_len {
            into.reserve_contiguous(max_len);
        }
        let fut = {
            let (ptr, cap) = {
                let unfilled = into.first_unfilled_slice();
                (unfilled.as_mut_ptr().cast::<u8>(), unfilled.len().min(max_len))
            };
            // SAFETY: `sockaddr_in` is valid when zeroed.
            let mut addr = Box::new(unsafe { std::mem::zeroed::<libc::sockaddr_in>() });
            let mut iov = Box::new(libc::iovec {
                iov_base: ptr.cast::<c_void>(),
                iov_len: cap,
            });
            // SAFETY: `msghdr` is valid when zeroed.
            let mut hdr = Box::new(unsafe { std::mem::zeroed::<libc::msghdr>() });
            hdr.msg_name = ptr::from_mut(&mut *addr).cast::<c_void>();
            hdr.msg_namelen = u32::try_from(size_of::<libc::sockaddr_in>()).expect("sockaddr_in fits u32");
            hdr.msg_iov = ptr::from_mut(&mut *iov);
            hdr.msg_iovlen = 1;

            let sqe = IoUringSqe {
                opcode: IORING_OP_RECVMSG,
                fd: self.fd.0,
                addr: ptr::from_ref(&*hdr) as u64,
                len: 1,
                ..IoUringSqe::default()
            };
            self.engine.submit_sqe(
                sqe,
                Some(into.extend_lifetime()),
                Some(UringExtra::Msg {
                    addr,
                    _iov: iov,
                    _hdr: hdr,
                }),
                Some(Arc::clone(&self.fd)),
            )?
        };
        let (n, extra) = fut.await?;
        let n_usize = n as usize;
        let peer = match extra {
            Some(UringExtra::Msg { addr, .. }) => from_sockaddr_in(&addr),
            _ => SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0)),
        };
        // SAFETY: Kernel `IORING_OP_RECVMSG` initialized `n_usize` bytes in `into`.
        unsafe {
            into.advance(n_usize);
        }
        Ok((n_usize, peer, into))
    }
}

const DIRECT_IO_ALIGN: usize = 4096;

#[derive(Debug)]
pub(crate) struct UringFile {
    engine: Arc<UringEngine>,
    fd: Arc<OwnedSocketFd>,
    direct_io: bool,
}

impl UringFile {
    #[inline]
    pub(crate) fn tx_allocator(&self) -> bytesbuf::alloc::BufferAllocator {
        self.engine.tx_allocator()
    }

    pub(crate) fn open(engine: Arc<UringEngine>, path: &Path, opts: crate::fs::OpenOptions) -> io::Result<Self> {
        let mut std_opts = StdOpenOptions::new();
        std_opts
            .read(opts.read)
            .write(opts.write)
            .create(opts.create)
            .truncate(opts.truncate);
        let direct_io = opts.direct_io == DirectIo::Require;
        if direct_io {
            std_opts.custom_flags(libc::O_DIRECT);
        }
        let file = std_opts.open(path)?;
        Ok(Self {
            engine,
            fd: Arc::new(OwnedSocketFd(file.into_raw_fd())),
            direct_io,
        })
    }

    pub(crate) async fn read_into_slab(&self, offset: u64, len: usize) -> io::Result<BytesBuf> {
        let buf = self
            .engine
            .recv_pool
            .try_acquire_buf()
            .unwrap_or_else(|| BytesBuf::with_capacity(len.min(DEFAULT_READ_CHUNK_SIZE)));
        let cap = len.min(buf.remaining_capacity());
        let (_, buf) = self.read_at(offset, cap, buf).await?;
        Ok(buf)
    }

    async fn read_raw_aligned<A: Allocator + Clone + Send + 'static>(
        &self,
        offset: u64,
        len: usize,
        mut into: BytesBuf<A>,
    ) -> io::Result<(usize, BytesBuf<A>)> {
        let fut = {
            let (ptr, cap) = {
                let unfilled = into.first_unfilled_slice();
                (unfilled.as_mut_ptr().cast::<u8>(), unfilled.len().min(len))
            };
            let sqe = if let Some(buf_index) = self.engine.fixed_buf_index(ptr, cap) {
                IoUringSqe {
                    opcode: IORING_OP_READ_FIXED,
                    fd: self.fd.0,
                    off: offset,
                    addr: ptr.expose_provenance() as u64,
                    len: u32::try_from(cap).unwrap_or(u32::MAX),
                    buf_index,
                    ..IoUringSqe::default()
                }
            } else {
                IoUringSqe {
                    opcode: IORING_OP_READ,
                    fd: self.fd.0,
                    off: offset,
                    addr: ptr.expose_provenance() as u64,
                    len: u32::try_from(cap).unwrap_or(u32::MAX),
                    ..IoUringSqe::default()
                }
            };
            self.engine
                .submit_sqe(sqe, Some(into.extend_lifetime()), None, Some(Arc::clone(&self.fd)))?
        };
        let (n, _) = fut.await?;
        let n_usize = n as usize;
        // SAFETY: Kernel `IORING_OP_READ(_FIXED)` initialized `n_usize` bytes in `into`.
        unsafe {
            into.advance(n_usize);
        }
        Ok((n_usize, into))
    }

    pub(crate) async fn read_at<A: Allocator + Clone + Send + 'static>(
        &self,
        offset: u64,
        len: usize,
        mut into: BytesBuf<A>,
    ) -> io::Result<(usize, BytesBuf<A>)> {
        if len == 0 {
            return Ok((0, into));
        }
        if into.remaining_capacity() == 0 {
            if self.direct_io {
                into.reserve_aligned(len.next_multiple_of(DIRECT_IO_ALIGN), DIRECT_IO_ALIGN);
            } else {
                into.reserve_in(len.min(self.engine.recv_pool.slot_size()), self.engine.recv_pool.pool());
            }
        }
        if self.direct_io {
            let align = DIRECT_IO_ALIGN as u64;
            let (ptr_aligned, cap_ok) = {
                let unfilled = into.first_unfilled_slice();
                (
                    (unfilled.as_ptr().addr() & (DIRECT_IO_ALIGN - 1)) == 0,
                    unfilled.len() >= len && (len & (DIRECT_IO_ALIGN - 1)) == 0,
                )
            };
            if !offset.is_multiple_of(align) || !ptr_aligned || !cap_ok {
                // Automatic 4 KiB sector-aligned bounce read for `O_DIRECT`.
                let aligned_off = (offset / align) * align;
                let head_skip = usize::try_from(offset - aligned_off).expect("head_skip < 4096");
                let aligned_len = (head_skip + len).next_multiple_of(DIRECT_IO_ALIGN);
                let bounce = BytesBuf::with_capacity_aligned(aligned_len, DIRECT_IO_ALIGN);
                let (got, bounce) = self.read_raw_aligned(aligned_off, aligned_len, bounce).await?;
                if got <= head_skip {
                    return Ok((0, into));
                }
                let take = (got - head_skip).min(len);
                let view = bounce.into_view().range(head_skip..head_skip + take);
                for s in view.slices() {
                    into.put_slice(s);
                }
                return Ok((take, into));
            }
        }
        self.read_raw_aligned(offset, len, into).await
    }

    pub(crate) async fn write_at(&self, offset: u64, data: BytesView) -> io::Result<usize> {
        if self.direct_io {
            let align = DIRECT_IO_ALIGN as u64;
            if !offset.is_multiple_of(align) || !data.len().is_multiple_of(DIRECT_IO_ALIGN) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "DirectIo::Require writes must be 4096-byte aligned in offset and length",
                ));
            }
            // If any slice is unaligned in memory or not sector-sized, bounce through a single 4 KiB aligned buffer.
            let needs_bounce = data
                .slices()
                .filter(|s| !s.is_empty())
                .any(|s| (s.as_ptr().addr() & (DIRECT_IO_ALIGN - 1)) != 0 || !s.len().is_multiple_of(DIRECT_IO_ALIGN));
            if needs_bounce {
                let mut aligned = BytesBuf::with_capacity_aligned(data.len(), DIRECT_IO_ALIGN);
                for s in data.slices() {
                    aligned.put_slice(s);
                }
                return self.write_at_raw(offset, aligned.into_view()).await;
            }
        }
        self.write_at_raw(offset, data).await
    }

    async fn write_at_raw(&self, mut offset: u64, data: BytesView) -> io::Result<usize> {
        let segments: SmallVec<[(usize, usize); 4]> = data
            .slices()
            .filter(|s| !s.is_empty())
            .map(|s| (s.as_ptr().expose_provenance(), s.len()))
            .collect();
        let mut total = 0usize;
        for (addr, len) in segments {
            let mut written = 0usize;
            while written < len {
                let chunk_len = (len - written).min(u32::MAX as usize);
                let ptr: *const u8 = ptr::with_exposed_provenance(addr + written);
                let sqe = if let Some(buf_index) = self.engine.fixed_buf_index(ptr, chunk_len) {
                    IoUringSqe {
                        opcode: IORING_OP_WRITE_FIXED,
                        fd: self.fd.0,
                        off: offset,
                        addr: (addr + written) as u64,
                        len: u32::try_from(chunk_len).expect("clamped to u32::MAX"),
                        buf_index,
                        ..IoUringSqe::default()
                    }
                } else {
                    IoUringSqe {
                        opcode: IORING_OP_WRITE,
                        fd: self.fd.0,
                        off: offset,
                        addr: (addr + written) as u64,
                        len: u32::try_from(chunk_len).expect("clamped to u32::MAX"),
                        ..IoUringSqe::default()
                    }
                };
                let fut = self
                    .engine
                    .submit_sqe(sqe, Some(data.extend_lifetime()), None, Some(Arc::clone(&self.fd)))?;
                let (n, _) = fut.await?;
                if n == 0 {
                    return Err(io::Error::new(io::ErrorKind::WriteZero, "io_uring write returned 0"));
                }
                let n_usize = n as usize;
                offset += n_usize as u64;
                written += n_usize;
                total += n_usize;
            }
        }
        Ok(total)
    }
}
