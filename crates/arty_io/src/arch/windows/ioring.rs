// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Native Windows 11 `IoRing` v3 async File engine sharing the worker's
//! [`PinnedSlabPool`](crate::slab::PinnedSlabPool) with Winsock RIO and
//! delivering completions onto the worker's primary IOCP port via
//! `SetIoRingCompletionEvent`.

use std::alloc::Allocator;
use std::cell::{RefCell, UnsafeCell};
use std::ffi::c_void;
use std::io;
use std::mem::MaybeUninit;
use std::os::windows::ffi::OsStrExt as _;
use std::path::Path;
use std::pin::Pin;
use std::ptr::{self, NonNull};
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::task::{Context, Poll, Waker};

use bytesbuf::raw::MemoryGuard;
use bytesbuf::{BytesBuf, BytesView};
use parking_lot::Mutex;
use smallvec::SmallVec;
use windows_sys::Win32::Foundation::{CloseHandle, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    CREATE_ALWAYS, CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_FLAG_OVERLAPPED, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_ALWAYS, OPEN_EXISTING,
    TRUNCATE_EXISTING,
};
use windows_sys::Win32::System::IO::PostQueuedCompletionStatus;
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
use windows_sys::Win32::System::Threading::{
    CloseThreadpoolWait, CreateEventW, CreateThreadpoolWait, INFINITE, PTP_CALLBACK_INSTANCE, PTP_WAIT, SetThreadpoolWait,
    WaitForThreadpoolWaitCallbacks,
};

use super::{IORING_CQ_KEY, OP_POOL_MAX, PooledBoxes, PortHandle};
use crate::slab::{PinnedSlabPool, RecvPool, SlabRegistry};

type HioRing = *mut c_void;
type HResult = i32;

const IORING_VERSION_3: u32 = 300;
const IORING_REF_RAW: u32 = 0;
const IORING_REF_REGISTERED: u32 = 1;
const S_OK: HResult = 0;
const HRESULT_ERROR_HANDLE_EOF: u32 = 0x8007_0026;
// `HRESULT_FROM_WIN32` encodes severity=1, `FACILITY_WIN32` (7) in the high 16 bits and the Win32
// error code in the low 16 bits.
const HRESULT_WIN32_PREFIX_MASK: u32 = 0xffff_0000;
const HRESULT_WIN32_PREFIX: u32 = 0x8007_0000;
const HRESULT_CODE_MASK: u32 = 0x0000_ffff;

const IORING_EMPTY: u8 = 0;
const IORING_REGISTERING: u8 = 1;
const IORING_WAITING: u8 = 2;
const IORING_COMPLETED: u8 = 3;

#[repr(C)]
#[derive(Clone, Copy)]
struct IoRingCapabilities {
    max_version: u32,
    max_submission_queue_size: u32,
    max_completion_queue_size: u32,
    feature_flags: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct IoRingCreateFlags {
    required: u32,
    advisory: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct IoRingBufferInfo {
    address: *mut c_void,
    length: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct IoRingRegisteredBuffer {
    buffer_index: u32,
    offset: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
union IoRingBufferRefUnion {
    address: *mut c_void,
    index_and_offset: IoRingRegisteredBuffer,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct IoRingBufferRef {
    kind: u32,
    buffer: IoRingBufferRefUnion,
}

#[repr(C)]
#[derive(Clone, Copy)]
union IoRingHandleRefUnion {
    handle: HANDLE,
    index: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct IoRingHandleRef {
    kind: u32,
    handle: IoRingHandleRefUnion,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct IoRingCqe {
    user_data: usize,
    result_code: HResult,
    information: usize,
}

type FnQueryCapabilities = unsafe extern "system" fn(*mut IoRingCapabilities) -> HResult;
type FnCreateIoRing = unsafe extern "system" fn(u32, IoRingCreateFlags, u32, u32, *mut HioRing) -> HResult;
type FnCloseIoRing = unsafe extern "system" fn(HioRing) -> HResult;
type FnSetCompletionEvent = unsafe extern "system" fn(HioRing, HANDLE) -> HResult;
type FnBuildRegisterBuffers = unsafe extern "system" fn(HioRing, u32, *const IoRingBufferInfo, usize) -> HResult;
type FnBuildCancelRequest = unsafe extern "system" fn(HioRing, IoRingHandleRef, usize, usize) -> HResult;
type FnBuildReadFile = unsafe extern "system" fn(HioRing, IoRingHandleRef, IoRingBufferRef, u32, u64, usize, u32) -> HResult;
type FnBuildWriteFile = unsafe extern "system" fn(HioRing, IoRingHandleRef, IoRingBufferRef, u32, u64, u32, usize, u32) -> HResult;
type FnSubmitIoRing = unsafe extern "system" fn(HioRing, u32, u32, *mut u32) -> HResult;
type FnPopCompletion = unsafe extern "system" fn(HioRing, *mut IoRingCqe) -> HResult;

struct IoRingFns {
    query_capabilities: FnQueryCapabilities,
    create_io_ring: FnCreateIoRing,
    close_io_ring: FnCloseIoRing,
    set_completion_event: FnSetCompletionEvent,
    build_register_buffers: FnBuildRegisterBuffers,
    build_cancel_request: FnBuildCancelRequest,
    build_read_file: FnBuildReadFile,
    build_write_file: FnBuildWriteFile,
    submit_io_ring: FnSubmitIoRing,
    pop_completion: FnPopCompletion,
}

fn load_symbol<T>(module: windows_sys::Win32::Foundation::HMODULE, name: &[u8]) -> io::Result<T> {
    // SAFETY: `module` is live `kernelbase.dll` and `name` is NUL-terminated ASCII.
    let ptr = unsafe { GetProcAddress(module, name.as_ptr()) }.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::Unsupported,
            format!("missing kernelbase symbol {:?}", std::str::from_utf8(name)),
        )
    })?;
    // SAFETY: Signature matches Windows 11 `ioringapi.h`.
    Ok(unsafe { std::mem::transmute_copy(&ptr) })
}

fn load_ioring_fns() -> io::Result<IoRingFns> {
    // SAFETY: `kernelbase.dll` is loaded in every Win32 process.
    let module = unsafe { GetModuleHandleA(c"kernelbase.dll".as_ptr().cast()) };
    if module.is_null() {
        return Err(io::Error::last_os_error());
    }
    Ok(IoRingFns {
        query_capabilities: load_symbol(module, b"QueryIoRingCapabilities\0")?,
        create_io_ring: load_symbol(module, b"CreateIoRing\0")?,
        close_io_ring: load_symbol(module, b"CloseIoRing\0")?,
        set_completion_event: load_symbol(module, b"SetIoRingCompletionEvent\0")?,
        build_register_buffers: load_symbol(module, b"BuildIoRingRegisterBuffers\0")?,
        build_cancel_request: load_symbol(module, b"BuildIoRingCancelRequest\0")?,
        build_read_file: load_symbol(module, b"BuildIoRingReadFile\0")?,
        build_write_file: load_symbol(module, b"BuildIoRingWriteFile\0")?,
        submit_io_ring: load_symbol(module, b"SubmitIoRing\0")?,
        pop_completion: load_symbol(module, b"PopIoRingCompletion\0")?,
    })
}

const fn raw_win32_from_hresult(hr: HResult) -> Option<i32> {
    let bits = hr.cast_unsigned();
    if bits & HRESULT_WIN32_PREFIX_MASK == HRESULT_WIN32_PREFIX {
        let code = bits & HRESULT_CODE_MASK;
        if code != 0 {
            return Some(code.cast_signed());
        }
    }
    None
}

fn hresult_to_io_error(hr: HResult) -> io::Error {
    if let Some(win32) = raw_win32_from_hresult(hr) {
        io::Error::from_raw_os_error(win32)
    } else {
        io::Error::other(format!("IoRing failed with HRESULT 0x{:08x}", hr.cast_unsigned()))
    }
}

fn hr_to_io(hr: HResult) -> io::Result<()> {
    if hr >= 0 { Ok(()) } else { Err(hresult_to_io_error(hr)) }
}

struct RingGuard {
    ring: HioRing,
    fns: IoRingFns,
    closed: bool,
    in_flight: std::collections::HashMap<usize, NonNull<IoRingOpState>>,
}

// SAFETY: Access to `HioRing` is serialized under `Mutex<RingGuard>`.
unsafe impl Send for RingGuard {}

impl Drop for RingGuard {
    fn drop(&mut self) {
        if !self.ring.is_null() {
            // SAFETY: Closing owned `HioRing` once on drop; once `CloseIoRing` returns,
            // kernel references to pending user buffers and `IoRingOpState` are torn down.
            unsafe {
                (self.fns.close_io_ring)(self.ring);
            }
        }
        // Retire any remaining kernel-referenced operations after `CloseIoRing`.
        for (_, op) in self.in_flight.drain() {
            // SAFETY: Every entry in `in_flight` holds one live kernel ref on `IoRingOpState`.
            let op_ref = unsafe { &*op.as_ptr() };
            op_ref.complete(Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "IoRing driver shut down before operation completed",
            )));
            // SAFETY: Releasing retired kernel ref after `CloseIoRing`.
            unsafe {
                IoRingOpState::release(op);
            }
        }
    }
}

struct IoRingWaitContext {
    port: PortHandle,
    event: usize,
    closed: Mutex<bool>,
}

/// Threadpool wait callback bridging `SetIoRingCompletionEvent` onto the worker's IOCP port.
unsafe extern "system" fn ioring_event_callback(_instance: PTP_CALLBACK_INSTANCE, context: *mut c_void, wait: PTP_WAIT, _wait_result: u32) {
    // SAFETY: `context` stays alive until `WaitForThreadpoolWaitCallbacks` finishes in `IoRingWaitBridge::drop`.
    let ctx = unsafe { &*context.cast::<IoRingWaitContext>() };
    let closed = ctx.closed.lock();
    if !*closed {
        // SAFETY: `port` outlives `IoRingEngine` (dropped before `CloseHandle(port)` in `WinShared::drop`).
        unsafe {
            PostQueuedCompletionStatus(ctx.port.as_raw(), 0, IORING_CQ_KEY, ptr::null());
        }
        // SAFETY: Re-arming the wait on the live auto-reset event while `*closed` is locked false.
        unsafe {
            SetThreadpoolWait(wait, ptr::with_exposed_provenance_mut(ctx.event), ptr::null());
        }
    }
}

struct IoRingWaitBridge {
    wait: PTP_WAIT,
    event: HANDLE,
    ctx: *mut IoRingWaitContext,
}

// SAFETY: Owned OS handles + heap context freed strictly after `WaitForThreadpoolWaitCallbacks`.
unsafe impl Send for IoRingWaitBridge {}
// SAFETY: `IoRingWaitBridge` fields are only touched during construction and `Drop`.
unsafe impl Sync for IoRingWaitBridge {}

impl Drop for IoRingWaitBridge {
    fn drop(&mut self) {
        if self.wait != 0 {
            {
                // SAFETY: `self.ctx` is valid until freed below.
                let mut closed = unsafe { &*self.ctx }.closed.lock();
                *closed = true;
                // SAFETY: Disarming wait under `closed` lock so no callback can re-arm after this point.
                unsafe {
                    SetThreadpoolWait(self.wait, ptr::null_mut(), ptr::null());
                }
            }
            // SAFETY: Cancels pending queued callbacks and waits for any active callback to return.
            unsafe {
                WaitForThreadpoolWaitCallbacks(self.wait, 1);
            }
            // SAFETY: All callbacks have finished; closing threadpool wait object once on drop.
            unsafe {
                CloseThreadpoolWait(self.wait);
            }
        }
        if !self.ctx.is_null() {
            // SAFETY: Zero threadpool callbacks remain; reclaiming `Box::into_raw` context.
            drop(unsafe { Box::from_raw(self.ctx) });
        }
        if !self.event.is_null() {
            // SAFETY: Closing owned auto-reset Win32 event handle once on drop.
            unsafe {
                CloseHandle(self.event);
            }
        }
    }
}

thread_local! {
    static IORING_OP_POOL: RefCell<PooledBoxes<IoRingOpState>> = const { RefCell::new(PooledBoxes(Vec::new())) };
}

struct OwnedFileHandle(HANDLE);

// SAFETY: Win32 overlapped file `HANDLE` is `Send + Sync` and closed once on final `Arc` drop.
unsafe impl Send for OwnedFileHandle {}
// SAFETY: See `Send` impl above.
unsafe impl Sync for OwnedFileHandle {}

impl std::fmt::Debug for OwnedFileHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("OwnedFileHandle").field(&self.0).finish()
    }
}

impl OwnedFileHandle {
    #[inline]
    fn raw(&self) -> HANDLE {
        self.0
    }
}

impl Drop for OwnedFileHandle {
    fn drop(&mut self) {
        if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
            // SAFETY: Closing owned Win32 file handle once on final `Arc` drop after every
            // queued or in-flight `IoRing` operation referencing it has completed or retired.
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

type PoppedCqe = (IoRingCqe, Option<NonNull<IoRingOpState>>);

struct IoRingOpState {
    state: AtomicU8,
    refs: AtomicU8,
    result: UnsafeCell<Option<io::Result<usize>>>,
    waker: UnsafeCell<Option<Waker>>,
    guard: UnsafeCell<Option<MemoryGuard>>,
    file_handle: UnsafeCell<Option<Arc<OwnedFileHandle>>>,
}

// SAFETY: Synchronized via the 4-state `state` atomic protocol and 2-ref `refs` lifetime count.
unsafe impl Send for IoRingOpState {}
// SAFETY: See `Send` impl above.
unsafe impl Sync for IoRingOpState {}

impl IoRingOpState {
    #[inline]
    fn acquire(guard: MemoryGuard, file_handle: Arc<OwnedFileHandle>) -> NonNull<Self> {
        let ptr = IORING_OP_POOL
            .try_with(|pool| pool.borrow_mut().0.pop())
            .ok()
            .flatten()
            .unwrap_or_else(|| {
                let boxed = Box::new(Self {
                    state: AtomicU8::new(IORING_EMPTY),
                    refs: AtomicU8::new(2),
                    result: UnsafeCell::new(None),
                    waker: UnsafeCell::new(None),
                    guard: UnsafeCell::new(None),
                    file_handle: UnsafeCell::new(None),
                });
                NonNull::from(Box::leak(boxed))
            });

        // SAFETY: Sole owner after popping from TLS freelist (or fresh allocation).
        let state = unsafe { &mut *ptr.as_ptr() };
        *state.guard.get_mut() = Some(guard);
        *state.file_handle.get_mut() = Some(file_handle);
        *state.result.get_mut() = None;
        *state.waker.get_mut() = None;
        state.state.store(IORING_EMPTY, Ordering::Relaxed);
        state.refs.store(2, Ordering::Release);
        ptr
    }

    #[inline]
    unsafe fn recycle_sole_owner(op: NonNull<Self>) {
        // SAFETY: Sole owner of `op`.
        let state = unsafe { &mut *op.as_ptr() };
        *state.guard.get_mut() = None;
        *state.file_handle.get_mut() = None;
        *state.result.get_mut() = None;
        *state.waker.get_mut() = None;
        let recycled = IORING_OP_POOL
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
    fn complete(&self, result: io::Result<usize>) {
        // SAFETY: Completion path holds exclusive ownership of `guard`, `file_handle`,
        // and `result` until `IORING_COMPLETED`.
        unsafe { *self.guard.get() = None };
        // SAFETY: See above.
        unsafe { *self.file_handle.get() = None };
        // SAFETY: See above.
        unsafe { *self.result.get() = Some(result) };
        let prev = self.state.swap(IORING_COMPLETED, Ordering::AcqRel);
        if prev == IORING_WAITING {
            // SAFETY: `AcqRel` swap synchronized with `poll()`'s `REGISTERING -> WAITING` CAS.
            if let Some(w) = unsafe { (*self.waker.get()).take() } {
                w.wake();
            }
        }
    }
}

#[derive(Debug)]
struct IoRingOpFuture {
    op: Option<NonNull<IoRingOpState>>,
    engine: Arc<IoRingEngine>,
    file_handle: Arc<OwnedFileHandle>,
}

// SAFETY: `IoRingOpState` is synchronized via atomic `state` + `refs`; `IoRingEngine` and `OwnedFileHandle` are `Send + Sync`.
unsafe impl Send for IoRingOpFuture {}

impl Drop for IoRingOpFuture {
    fn drop(&mut self) {
        if let Some(op_ptr) = self.op.take() {
            // SAFETY: `self.op` held one ref keeping `op_ptr` live until `release` below.
            let already_done = unsafe { (*op_ptr.as_ptr()).state.load(Ordering::Acquire) == IORING_COMPLETED };
            if !already_done {
                self.engine.cancel_best_effort(self.file_handle.raw(), op_ptr.as_ptr().addr());
            }
            // SAFETY: Releasing caller's ref; kernel keeps its ref + `MemoryGuard` + `OwnedFileHandle` until the CQE arrives.
            unsafe {
                IoRingOpState::release(op_ptr);
            }
        }
    }
}

impl Future for IoRingOpFuture {
    type Output = io::Result<usize>;

    #[inline]
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let op_ptr = self.op.expect("IoRingOpFuture must not be polled after completion");
        // SAFETY: `self.op` holds one ref keeping `op_ptr` valid.
        let op = unsafe { &*op_ptr.as_ptr() };

        // Fast path 1: already completed.
        if op.state.load(Ordering::Acquire) == IORING_COMPLETED {
            // SAFETY: `Acquire` observed `IORING_COMPLETED`, synchronizing with `complete()`.
            let res = unsafe { (*op.result.get()).take().expect("completed IoRing op missing result") };
            self.op = None;
            // SAFETY: Transferring caller ref out of `self`.
            unsafe {
                IoRingOpState::release(op_ptr);
            }
            return Poll::Ready(res);
        }

        // Fast path 2: non-blocking CQ drain for warm-cache / NVMe completions without IOCP hop.
        if self.engine.try_drain_cq() && op.state.load(Ordering::Acquire) == IORING_COMPLETED {
            // SAFETY: `Acquire` observed `IORING_COMPLETED`.
            let res = unsafe { (*op.result.get()).take().expect("completed IoRing op missing result") };
            self.op = None;
            // SAFETY: Transferring caller ref out of `self`.
            unsafe {
                IoRingOpState::release(op_ptr);
            }
            return Poll::Ready(res);
        }

        // Lock-free waker registration.
        loop {
            let cur = op.state.load(Ordering::Acquire);
            if cur == IORING_COMPLETED {
                // SAFETY: `Acquire` observed `IORING_COMPLETED`.
                let res = unsafe { (*op.result.get()).take().expect("completed IoRing op missing result") };
                self.op = None;
                // SAFETY: Transferring caller ref out of `self`.
                unsafe {
                    IoRingOpState::release(op_ptr);
                }
                return Poll::Ready(res);
            }
            if cur == IORING_REGISTERING {
                std::hint::spin_loop();
                continue;
            }
            if op
                .state
                .compare_exchange(cur, IORING_REGISTERING, Ordering::Acquire, Ordering::Acquire)
                .is_ok()
            {
                // SAFETY: Only this thread enters `IORING_REGISTERING`.
                unsafe {
                    *op.waker.get() = Some(cx.waker().clone());
                }
                if op
                    .state
                    .compare_exchange(IORING_REGISTERING, IORING_WAITING, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
                {
                    return Poll::Pending;
                }
                // `complete()` swapped `IORING_REGISTERING -> IORING_COMPLETED` while we wrote `waker`.
                // SAFETY: Sole access to `waker` and `result`.
                unsafe { *op.waker.get() = None };
                // SAFETY: See above.
                let res = unsafe { (*op.result.get()).take().expect("completed IoRing op missing result") };
                self.op = None;
                // SAFETY: Transferring caller ref out of `self`.
                unsafe {
                    IoRingOpState::release(op_ptr);
                }
                return Poll::Ready(res);
            }
        }
    }
}

pub(crate) struct IoRingEngine {
    // Field drop order matters: `_wait_bridge` stops callbacks first, then `ring` closes `HioRing`.
    _wait_bridge: IoRingWaitBridge,
    ring: Mutex<RingGuard>,
    recv_pool: RecvPool,
    tx_pool: PinnedSlabPool,
    registry: SlabRegistry<(u32, usize)>,
}

impl std::fmt::Debug for IoRingEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IoRingEngine")
            .field("slot_size", &self.recv_pool.slot_size())
            .field("slot_count", &self.recv_pool.slot_count())
            .finish_non_exhaustive()
    }
}

impl IoRingEngine {
    pub(crate) fn new(port: PortHandle, rx_pool: PinnedSlabPool, tx_pool: PinnedSlabPool) -> io::Result<Self> {
        let fns = load_ioring_fns()?;
        let mut caps = IoRingCapabilities {
            max_version: 0,
            max_submission_queue_size: 0,
            max_completion_queue_size: 0,
            feature_flags: 0,
        };
        // SAFETY: Querying OS `IoRing` capabilities.
        hr_to_io(unsafe { (fns.query_capabilities)(&raw mut caps) })?;
        if caps.max_version < IORING_VERSION_3 {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                format!(
                    "Windows 11 IoRing v3 (300) required; host supports max_version={}",
                    caps.max_version
                ),
            ));
        }

        let mut ring: HioRing = ptr::null_mut();
        let flags = IoRingCreateFlags { required: 0, advisory: 0 };
        // SAFETY: Creating Windows 11 `IoRing` v3 with 256 SQ / 512 CQ entries.
        hr_to_io(unsafe { (fns.create_io_ring)(IORING_VERSION_3, flags, 256, 512, &raw mut ring) })?;
        let guard = RingGuard {
            ring,
            fns,
            closed: false,
            in_flight: std::collections::HashMap::new(),
        };

        let rx_count = rx_pool.slot_count();
        let rx_size = u32::try_from(rx_pool.slot_size()).expect("rx slot_size fits u32");
        let tx_count = tx_pool.slot_count();
        let tx_size = u32::try_from(tx_pool.slot_size()).expect("tx slot_size fits u32");
        let mut buf_infos: Vec<IoRingBufferInfo> = Vec::with_capacity(rx_count + tx_count);
        for i in 0..rx_count {
            let idx = u32::try_from(i).expect("slot index fits u32");
            buf_infos.push(IoRingBufferInfo {
                address: rx_pool.slot_ptr(idx).as_ptr().cast(),
                length: rx_size,
            });
        }
        for i in 0..tx_count {
            let idx = u32::try_from(i).expect("slot index fits u32");
            buf_infos.push(IoRingBufferInfo {
                address: tx_pool.slot_ptr(idx).as_ptr().cast(),
                length: tx_size,
            });
        }
        let reg_user_data = 1usize;
        // SAFETY: Registering live pinned slots inside `rx_pool` and `tx_pool` before attaching completion event.
        hr_to_io(unsafe {
            (guard.fns.build_register_buffers)(
                guard.ring,
                u32::try_from(buf_infos.len()).expect("total slot count fits u32"),
                buf_infos.as_ptr(),
                reg_user_data,
            )
        })?;
        let mut submitted: u32 = 0;
        // SAFETY: Submitting buffer registration SQE and waiting synchronously for its one-time setup completion.
        hr_to_io(unsafe { (guard.fns.submit_io_ring)(guard.ring, 1, INFINITE, &raw mut submitted) })?;
        let cqe = pop_one_cqe(&guard)?;
        debug_assert_eq!(cqe.user_data, reg_user_data);
        hr_to_io(cqe.result_code)?;

        // Wire `SetIoRingCompletionEvent` -> Win32 threadpool wait -> worker IOCP port (`IORING_CQ_KEY`).
        // SAFETY: Creating unnamed auto-reset Win32 event.
        let event = unsafe { CreateEventW(ptr::null(), 0, 0, ptr::null()) };
        if event.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: Attaching live auto-reset event to live `HioRing`.
        if let Err(e) = hr_to_io(unsafe { (guard.fns.set_completion_event)(guard.ring, event) }) {
            // SAFETY: Cleanup event handle on failure.
            unsafe { CloseHandle(event) };
            return Err(e);
        }

        let ctx = Box::into_raw(Box::new(IoRingWaitContext {
            port,
            event: event.expose_provenance(),
            closed: Mutex::new(false),
        }));
        // SAFETY: `ctx` remains valid until freed in `IoRingWaitBridge::drop` after `WaitForThreadpoolWaitCallbacks`.
        let wait = unsafe { CreateThreadpoolWait(Some(ioring_event_callback), ctx.cast(), ptr::null()) };
        if wait == 0 {
            let err = io::Error::last_os_error();
            // SAFETY: Wait creation failed; no callback can run.
            drop(unsafe { Box::from_raw(ctx) });
            // SAFETY: Closing owned event handle on failure.
            unsafe { CloseHandle(event) };
            return Err(err);
        }
        let wait_bridge = IoRingWaitBridge { wait, event, ctx };
        // SAFETY: Arming threadpool wait on `event`.
        unsafe {
            SetThreadpoolWait(wait_bridge.wait, wait_bridge.event, ptr::null());
        }

        let registry = SlabRegistry::new();
        let _ = registry
            .register_pool(&rx_pool, (0, rx_pool.slot_size()))
            .ok_or_else(|| io::Error::other("IoRing SlabRegistry full"))?;
        let tx_base = u32::try_from(rx_count).expect("rx slot_count fits u32");
        let _ = registry
            .register_pool(&tx_pool, (tx_base, tx_pool.slot_size()))
            .ok_or_else(|| io::Error::other("IoRing SlabRegistry full"))?;
        let recv_pool = RecvPool::new(rx_pool);

        Ok(Self {
            _wait_bridge: wait_bridge,
            ring: Mutex::new(guard),
            recv_pool,
            tx_pool,
            registry,
        })
    }

    #[inline]
    pub(crate) fn tx_allocator(&self) -> bytesbuf::alloc::BufferAllocator {
        let block_size = std::num::NonZeroUsize::new(self.tx_pool.slot_size()).expect("slot_size is nonzero");
        bytesbuf::alloc::BufferAllocator::with_preferred_block_size(self.tx_pool.clone(), block_size)
    }

    /// Non-blocking opportunistic CQ drain used on `IoRingOpFuture::poll()` fast path.
    pub(crate) fn try_drain_cq(&self) -> bool {
        let mut batch: [MaybeUninit<PoppedCqe>; 64] = [const { MaybeUninit::uninit() }; 64];
        let count = {
            let Some(mut guard) = self.ring.try_lock() else {
                return false;
            };
            pop_batch(&mut guard, &mut batch)
        };
        if count > 0 {
            // SAFETY: `pop_batch` initialized the first `count` entries.
            let slice = unsafe { std::slice::from_raw_parts(batch.as_ptr().cast::<PoppedCqe>(), count) };
            Self::dispatch_cqes(slice);
            true
        } else {
            false
        }
    }

    pub(crate) fn shutdown(&self) {
        {
            let mut guard = self.ring.lock();
            guard.closed = true;
        }
        let _ = self.drain_cq();
    }

    pub(crate) fn has_in_flight(&self) -> bool {
        !self.ring.lock().in_flight.is_empty()
    }

    /// Drains all available CQEs after IOCP receives `IORING_CQ_KEY`.
    pub(crate) fn drain_cq(&self) -> bool {
        let mut batch: [MaybeUninit<PoppedCqe>; 64] = [const { MaybeUninit::uninit() }; 64];
        let mut woke_any = false;
        loop {
            let count = {
                let mut guard = self.ring.lock();
                pop_batch(&mut guard, &mut batch)
            };
            if count > 0 {
                // SAFETY: `pop_batch` initialized the first `count` entries.
                let slice = unsafe { std::slice::from_raw_parts(batch.as_ptr().cast::<PoppedCqe>(), count) };
                if Self::dispatch_cqes(slice) {
                    woke_any = true;
                }
            }
            if count < batch.len() {
                break;
            }
        }
        woke_any
    }

    fn dispatch_cqes(cqes: &[PoppedCqe]) -> bool {
        let mut woke_any = false;
        for &(cqe, op) in cqes {
            let Some(op) = op else {
                continue;
            };
            let res = if cqe.result_code.cast_unsigned() == HRESULT_ERROR_HANDLE_EOF {
                Ok(0)
            } else if cqe.result_code >= 0 {
                Ok(cqe.information)
            } else {
                Err(hresult_to_io_error(cqe.result_code))
            };
            // SAFETY: Kernel ref removed from `in_flight` keeps `op` valid through `complete`.
            let op_ref = unsafe { &*op.as_ptr() };
            op_ref.complete(res);
            // SAFETY: Releasing kernel ref immediately after completion.
            unsafe {
                IoRingOpState::release(op);
            }
            woke_any = true;
        }
        woke_any
    }

    fn cancel_best_effort(&self, handle: HANDLE, op_user_data: usize) {
        let handle_ref = IoRingHandleRef {
            kind: IORING_REF_RAW,
            handle: IoRingHandleRefUnion { handle },
        };
        let guard = self.ring.lock();
        // SAFETY: Best-effort cancellation of in-flight `op_user_data` with `user_data = 0` so its CQE is ignored.
        let hr = unsafe { (guard.fns.build_cancel_request)(guard.ring, handle_ref, op_user_data, 0) };
        if hr >= 0 {
            let mut submitted: u32 = 0;
            // SAFETY: Non-blocking submit of cancellation request.
            let _ = unsafe { (guard.fns.submit_io_ring)(guard.ring, 0, 0, &raw mut submitted) };
        }
    }

    fn submit_read(
        self: &Arc<Self>,
        handle: &Arc<OwnedFileHandle>,
        buf_ref: IoRingBufferRef,
        len: u32,
        offset: u64,
        guard: MemoryGuard,
    ) -> io::Result<IoRingOpFuture> {
        self.submit_op(handle, guard, |ring_guard, handle_ref, user_data| {
            // SAFETY: Buffer and file handle stay pinned inside `op` until kernel delivers the CQE
            // or `CloseIoRing` tears down the ring.
            unsafe { (ring_guard.fns.build_read_file)(ring_guard.ring, handle_ref, buf_ref, len, offset, user_data, 0) }
        })
    }

    fn submit_write(
        self: &Arc<Self>,
        handle: &Arc<OwnedFileHandle>,
        buf_ref: IoRingBufferRef,
        len: u32,
        offset: u64,
        guard: MemoryGuard,
    ) -> io::Result<IoRingOpFuture> {
        self.submit_op(handle, guard, |ring_guard, handle_ref, user_data| {
            // SAFETY: Buffer and file handle stay pinned inside `op` until kernel delivers the CQE
            // or `CloseIoRing` tears down the ring.
            unsafe { (ring_guard.fns.build_write_file)(ring_guard.ring, handle_ref, buf_ref, len, offset, 0, user_data, 0) }
        })
    }

    fn submit_op(
        self: &Arc<Self>,
        handle: &Arc<OwnedFileHandle>,
        guard: MemoryGuard,
        build_sqe: impl FnOnce(&RingGuard, IoRingHandleRef, usize) -> HResult,
    ) -> io::Result<IoRingOpFuture> {
        enum SubmitError {
            /// SQE was never added to the ring; caller is sole owner of `op`.
            NotQueued(io::Error),
            /// SQE was queued on the ring before `SubmitIoRing` failed; the ring still
            /// holds its reference in `in_flight` until a later completion or ring close.
            Queued(io::Error),
        }

        let op = IoRingOpState::acquire(guard, Arc::clone(handle));
        let user_data = op.as_ptr().addr();
        let handle_ref = IoRingHandleRef {
            kind: IORING_REF_RAW,
            handle: IoRingHandleRefUnion { handle: handle.raw() },
        };
        let submit_res = {
            let mut ring_guard = self.ring.lock();
            if ring_guard.closed {
                Err(SubmitError::NotQueued(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "IoRing driver is shut down",
                )))
            } else {
                let build_hr = build_sqe(&ring_guard, handle_ref, user_data);
                if build_hr < 0 {
                    Err(SubmitError::NotQueued(hresult_to_io_error(build_hr)))
                } else {
                    // Once `build_sqe` succeeds, the ring's submission queue references `op`,
                    // its `MemoryGuard`, and its `OwnedFileHandle`, so record `(user_data, op)` in
                    // `in_flight` unconditionally even if `SubmitIoRing` fails with `submitted == 0`.
                    ring_guard.in_flight.insert(user_data, op);
                    let mut submitted: u32 = 0;
                    // SAFETY: Non-blocking `SubmitIoRing(0, 0)` submits SQE without blocking the worker thread.
                    let sub_hr = unsafe { (ring_guard.fns.submit_io_ring)(ring_guard.ring, 0, 0, &raw mut submitted) };
                    if sub_hr < 0 && submitted == 0 {
                        Err(SubmitError::Queued(hresult_to_io_error(sub_hr)))
                    } else {
                        Ok(())
                    }
                }
            }
        };
        match submit_res {
            Ok(()) => Ok(IoRingOpFuture {
                op: Some(op),
                engine: Arc::clone(self),
                file_handle: Arc::clone(handle),
            }),
            Err(SubmitError::NotQueued(e)) => {
                // SAFETY: Submission never entered the ring; we are sole owner of `op`.
                unsafe {
                    IoRingOpState::recycle_sole_owner(op);
                }
                Err(e)
            }
            Err(SubmitError::Queued(e)) => {
                // SAFETY: Release only the caller's ref; the ring keeps its ref, `MemoryGuard`,
                // and `OwnedFileHandle` tracked in `in_flight` until completion or `CloseIoRing`.
                unsafe {
                    IoRingOpState::release(op);
                }
                Err(e)
            }
        }
    }

    fn buffer_ref(&self, ptr: *const u8, len: usize) -> IoRingBufferRef {
        if let Some(m) = self.registry.lookup(ptr, len)
            && m.first_slot == m.last_slot
        {
            let (base_index, slot_size) = m.meta;
            let slot_index = base_index + u32::try_from(m.first_slot).expect("slot index fits u32");
            let slot_offset = u32::try_from(m.offset - m.first_slot * slot_size).expect("in-slot offset fits u32");
            IoRingBufferRef {
                kind: IORING_REF_REGISTERED,
                buffer: IoRingBufferRefUnion {
                    index_and_offset: IoRingRegisteredBuffer {
                        buffer_index: slot_index,
                        offset: slot_offset,
                    },
                },
            }
        } else {
            IoRingBufferRef {
                kind: IORING_REF_RAW,
                buffer: IoRingBufferRefUnion {
                    address: ptr.cast_mut().cast(),
                },
            }
        }
    }
}

fn pop_batch(guard: &mut RingGuard, out: &mut [MaybeUninit<PoppedCqe>]) -> usize {
    let mut n = 0;
    while n < out.len() {
        let mut cqe = IoRingCqe {
            user_data: 0,
            result_code: 0,
            information: 0,
        };
        // SAFETY: Live `HioRing`; `S_OK` (0) means a CQE was popped, `S_FALSE` (1) means empty.
        let hr = unsafe { (guard.fns.pop_completion)(guard.ring, &raw mut cqe) };
        if hr != S_OK {
            break;
        }
        let op = if cqe.user_data != 0 {
            guard.in_flight.remove(&cqe.user_data)
        } else {
            None
        };
        out[n].write((cqe, op));
        n += 1;
    }
    n
}

fn pop_one_cqe(guard: &RingGuard) -> io::Result<IoRingCqe> {
    let mut cqe = IoRingCqe {
        user_data: 0,
        result_code: 0,
        information: 0,
    };
    // SAFETY: Live `HioRing`; must check `hr == S_OK` (0) because empty returns positive `S_FALSE` (1).
    let hr = unsafe { (guard.fns.pop_completion)(guard.ring, &raw mut cqe) };
    if hr < 0 {
        return Err(hresult_to_io_error(hr));
    }
    if hr != S_OK {
        return Err(io::Error::other(format!(
            "PopIoRingCompletion returned non-S_OK HRESULT 0x{:08x}",
            hr.cast_unsigned()
        )));
    }
    Ok(cqe)
}

#[derive(Debug)]
pub(crate) struct IoRingFile {
    engine: Arc<IoRingEngine>,
    handle: Arc<OwnedFileHandle>,
}

impl IoRingFile {
    #[inline]
    pub(crate) fn tx_allocator(&self) -> bytesbuf::alloc::BufferAllocator {
        self.engine.tx_allocator()
    }

    pub(crate) fn open(engine: Arc<IoRingEngine>, path: &Path, opts: crate::fs::OpenOptions) -> io::Result<Self> {
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
        let mut access = 0u32;
        if opts.read {
            access |= GENERIC_READ;
        }
        if opts.write {
            access |= GENERIC_WRITE;
        }
        let disposition = match (opts.create, opts.truncate) {
            (true, true) => CREATE_ALWAYS,
            (true, false) => OPEN_ALWAYS,
            (false, true) => TRUNCATE_EXISTING,
            (false, false) => OPEN_EXISTING,
        };
        // SAFETY: Valid UTF-16 path and Win32 flags.
        let handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                access,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                ptr::null(),
                disposition,
                FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OVERLAPPED,
                ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            engine,
            handle: Arc::new(OwnedFileHandle(handle)),
        })
    }

    pub(crate) async fn read_into_slab(&self, offset: u64, len: usize) -> io::Result<BytesBuf> {
        if len == 0 {
            return Ok(BytesBuf::new());
        }
        let Some(mut buf) = self.engine.recv_pool.try_acquire_buf() else {
            let want = len.min(self.engine.recv_pool.slot_size());
            let (_, buf) = self.read_at(offset, want, BytesBuf::with_capacity(want)).await?;
            return Ok(buf);
        };
        let want = len.min(buf.remaining_capacity());
        if want == 0 {
            return Ok(buf);
        }
        let fut = {
            let ptr = buf.first_unfilled_slice().as_ptr().cast::<u8>();
            let m = self
                .engine
                .registry
                .lookup(ptr, want)
                .ok_or_else(|| io::Error::other("RecvPool slot not found in IoRing SlabRegistry"))?;
            let slot_index = u32::try_from(m.first_slot).expect("slot index fits u32");
            let slot_offset = u32::try_from(m.offset - m.first_slot * self.engine.recv_pool.slot_size()).expect("in-slot offset fits u32");
            let buf_ref = IoRingBufferRef {
                kind: IORING_REF_REGISTERED,
                buffer: IoRingBufferRefUnion {
                    index_and_offset: IoRingRegisteredBuffer {
                        buffer_index: slot_index,
                        offset: slot_offset,
                    },
                },
            };
            let guard = buf.extend_lifetime();
            self.engine
                .submit_read(&self.handle, buf_ref, u32::try_from(want).expect("want fits u32"), offset, guard)?
        };
        let bytes_read = fut.await?;
        // SAFETY: `IoRing` wrote `bytes_read` bytes into `buf`'s registered slab slot.
        unsafe {
            buf.advance(bytes_read);
        }
        Ok(buf)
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
            into.reserve_in(len.min(self.engine.recv_pool.slot_size()), self.engine.recv_pool.pool());
        }
        let fut = {
            let (ptr, cap) = {
                let unfilled = into.first_unfilled_slice();
                (unfilled.as_mut_ptr().cast::<u8>(), unfilled.len().min(len))
            };
            let buf_ref = self.engine.buffer_ref(ptr, cap);
            let guard = into.extend_lifetime();
            self.engine
                .submit_read(&self.handle, buf_ref, u32::try_from(cap).expect("cap fits u32"), offset, guard)?
        };
        let bytes_read = fut.await?;
        // SAFETY: `IoRing` initialized `bytes_read` bytes in `into`.
        unsafe {
            into.advance(bytes_read);
        }
        Ok((bytes_read, into))
    }

    pub(crate) async fn write_at(&self, mut offset: u64, data: BytesView) -> io::Result<usize> {
        let segments: SmallVec<[(usize, usize); 4]> = data
            .slices()
            .filter(|s| !s.is_empty())
            .map(|s| (s.as_ptr().expose_provenance(), s.len()))
            .collect();
        let mut total = 0usize;
        for (addr, len) in segments {
            let mut written_in_seg = 0usize;
            while written_in_seg < len {
                let remaining = (len - written_in_seg).min(u32::MAX as usize);
                let fut = {
                    let ptr: *const u8 = ptr::with_exposed_provenance(addr + written_in_seg);
                    let buf_ref = self.engine.buffer_ref(ptr, remaining);
                    let guard = data.extend_lifetime();
                    self.engine.submit_write(
                        &self.handle,
                        buf_ref,
                        u32::try_from(remaining).expect("clamped to u32::MAX"),
                        offset,
                        guard,
                    )?
                };
                let written = fut.await?;
                if written == 0 {
                    return Err(io::Error::new(io::ErrorKind::WriteZero, "IoRing write returned 0 bytes"));
                }
                offset += written as u64;
                written_in_seg += written;
                total += written;
            }
        }
        Ok(total)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Weak;
    use std::sync::atomic::{AtomicBool, AtomicUsize};

    use super::*;

    const E_FAIL: HResult = 0x8000_4005_u32.cast_signed();
    const E_ACCESSDENIED: HResult = 0x8007_0005_u32.cast_signed();
    const HRESULT_FILE_NOT_FOUND: HResult = 0x8007_0002_u32.cast_signed();
    const IORING_E_SUBMISSION_QUEUE_FULL: HResult = 0x8046_0003_u32.cast_signed();
    const S_FALSE: HResult = 1;

    static LAST_QUEUED_USER_DATA: AtomicUsize = AtomicUsize::new(0);
    static POP_ONCE_PENDING: AtomicBool = AtomicBool::new(false);
    static CLOSE_CALLED: AtomicBool = AtomicBool::new(false);
    static HANDLE_ALIVE_ON_CLOSE: AtomicBool = AtomicBool::new(false);

    struct StubRingState {
        handle_weak: Weak<OwnedFileHandle>,
    }

    unsafe extern "system" fn stub_query_caps(_: *mut IoRingCapabilities) -> HResult {
        S_OK
    }

    unsafe extern "system" fn stub_create_ring(_: u32, _: IoRingCreateFlags, _: u32, _: u32, _: *mut HioRing) -> HResult {
        S_OK
    }

    unsafe extern "system" fn stub_close_ring(ring: HioRing) -> HResult {
        CLOSE_CALLED.store(true, Ordering::SeqCst);
        if !ring.is_null() {
            // SAFETY: Test passed a boxed `StubRingState` pointer as the fake `HioRing`.
            let state = unsafe { &*ring.cast::<StubRingState>() };
            HANDLE_ALIVE_ON_CLOSE.store(state.handle_weak.strong_count() > 0, Ordering::SeqCst);
        }
        S_OK
    }

    unsafe extern "system" fn stub_set_event(_: HioRing, _: HANDLE) -> HResult {
        S_OK
    }

    unsafe extern "system" fn stub_register_buffers(_: HioRing, _: u32, _: *const IoRingBufferInfo, _: usize) -> HResult {
        S_OK
    }

    unsafe extern "system" fn stub_cancel(_: HioRing, _: IoRingHandleRef, _: usize, _: usize) -> HResult {
        S_OK
    }

    unsafe extern "system" fn stub_build_read(
        _: HioRing,
        _: IoRingHandleRef,
        _: IoRingBufferRef,
        _: u32,
        _: u64,
        _: usize,
        _: u32,
    ) -> HResult {
        S_OK
    }

    unsafe extern "system" fn stub_build_write(
        _: HioRing,
        _: IoRingHandleRef,
        _: IoRingBufferRef,
        _: u32,
        _: u64,
        _: u32,
        _: usize,
        _: u32,
    ) -> HResult {
        S_OK
    }

    unsafe extern "system" fn stub_submit_fail(_: HioRing, _: u32, _: u32, submitted: *mut u32) -> HResult {
        // SAFETY: `submit_op` passes a valid stack `&raw mut submitted`.
        unsafe { *submitted = 0 };
        E_FAIL
    }

    unsafe extern "system" fn stub_pop_cqe(_: HioRing, out: *mut IoRingCqe) -> HResult {
        if POP_ONCE_PENDING.swap(false, Ordering::SeqCst) {
            let user_data = LAST_QUEUED_USER_DATA.load(Ordering::SeqCst);
            // SAFETY: `pop_batch` passes a valid stack `&raw mut cqe`.
            unsafe {
                *out = IoRingCqe {
                    user_data,
                    result_code: S_OK,
                    information: 0,
                };
            }
            S_OK
        } else {
            S_FALSE
        }
    }

    fn make_stub_engine(fake_ring: HioRing) -> Arc<IoRingEngine> {
        let rx_pool = PinnedSlabPool::new(4096, 1).unwrap();
        let tx_pool = PinnedSlabPool::new(4096, 1).unwrap();
        Arc::new(IoRingEngine {
            _wait_bridge: IoRingWaitBridge {
                wait: 0,
                event: ptr::null_mut(),
                ctx: ptr::null_mut(),
            },
            ring: Mutex::new(RingGuard {
                ring: fake_ring,
                fns: IoRingFns {
                    query_capabilities: stub_query_caps,
                    create_io_ring: stub_create_ring,
                    close_io_ring: stub_close_ring,
                    set_completion_event: stub_set_event,
                    build_register_buffers: stub_register_buffers,
                    build_cancel_request: stub_cancel,
                    build_read_file: stub_build_read,
                    build_write_file: stub_build_write,
                    submit_io_ring: stub_submit_fail,
                    pop_completion: stub_pop_cqe,
                },
                closed: false,
                in_flight: std::collections::HashMap::new(),
            }),
            recv_pool: RecvPool::new(rx_pool),
            tx_pool,
            registry: SlabRegistry::new(),
        })
    }

    #[test]
    fn queued_submit_error_retains_file_handle_until_ring_teardown_or_completion() {
        // Guard against parallel execution touching the stub test statics.
        static TEST_LOCK: Mutex<()> = Mutex::new(());
        let _lock = TEST_LOCK.lock();

        // Case 1: `SubmitError::Queued` keeps `OwnedFileHandle` alive after `IoRingFile`
        // drops, until `RingGuard::drop` runs `CloseIoRing` and retires `in_flight`.
        CLOSE_CALLED.store(false, Ordering::SeqCst);
        HANDLE_ALIVE_ON_CLOSE.store(false, Ordering::SeqCst);
        POP_ONCE_PENDING.store(false, Ordering::SeqCst);

        let handle = Arc::new(OwnedFileHandle(ptr::null_mut()));
        let weak = Arc::downgrade(&handle);
        let stub_state = Box::new(StubRingState {
            handle_weak: Weak::clone(&weak),
        });
        let stub_ptr = Box::into_raw(stub_state);
        let engine = make_stub_engine(stub_ptr.cast());

        let err = engine
            .submit_op(&handle, MemoryGuard::default(), |_, _, user_data| {
                LAST_QUEUED_USER_DATA.store(user_data, Ordering::SeqCst);
                S_OK
            })
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Other);
        assert_eq!(err.raw_os_error(), None);
        assert!(err.to_string().contains("0x80004005"));
        assert!(engine.has_in_flight());

        // Caller drops its `File`/`OwnedFileHandle`, but the queued SQE still pins it.
        drop(handle);
        assert_eq!(weak.strong_count(), 1);

        // Ring teardown calls `CloseIoRing` while handle is STILL live, then releases it.
        drop(engine);
        assert!(CLOSE_CALLED.load(Ordering::SeqCst));
        assert!(HANDLE_ALIVE_ON_CLOSE.load(Ordering::SeqCst));
        assert_eq!(weak.strong_count(), 0);
        // SAFETY: `stub_ptr` was created via `Box::into_raw` above and `engine` has dropped.
        drop(unsafe { Box::from_raw(stub_ptr) });

        // Case 2: `SubmitError::Queued` releases `OwnedFileHandle` when the queued SQE
        // completes via `drain_cq`.
        let handle = Arc::new(OwnedFileHandle(ptr::null_mut()));
        let weak = Arc::downgrade(&handle);
        let engine = make_stub_engine(ptr::null_mut());
        let err = engine
            .submit_op(&handle, MemoryGuard::default(), |_, _, user_data| {
                LAST_QUEUED_USER_DATA.store(user_data, Ordering::SeqCst);
                S_OK
            })
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Other);
        assert_eq!(err.raw_os_error(), None);
        assert!(err.to_string().contains("0x80004005"));
        drop(handle);
        assert_eq!(weak.strong_count(), 1);

        POP_ONCE_PENDING.store(true, Ordering::SeqCst);
        assert!(engine.drain_cq());
        assert!(!engine.has_in_flight());
        assert_eq!(weak.strong_count(), 0);
        drop(engine);

        // Case 3: `SubmitError::NotQueued` drops `OwnedFileHandle` immediately and converts
        // Win32-facility HRESULTs into their raw Win32 OS error codes.
        let handle = Arc::new(OwnedFileHandle(ptr::null_mut()));
        let weak = Arc::downgrade(&handle);
        let engine = make_stub_engine(ptr::null_mut());
        let err = engine
            .submit_op(&handle, MemoryGuard::default(), |_, _, _| E_ACCESSDENIED)
            .unwrap_err();
        assert_eq!(err.raw_os_error(), Some(5));
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        assert!(!engine.has_in_flight());
        drop(handle);
        assert_eq!(weak.strong_count(), 0);
    }

    #[test]
    fn hresult_conversion_extracts_win32_codes_and_preserves_other_hresults() {
        hr_to_io(S_OK).unwrap();
        hr_to_io(S_FALSE).unwrap();

        // Win32-facility HRESULTs map to their Win32 OS error code and `ErrorKind`.
        let access_denied = hr_to_io(E_ACCESSDENIED).unwrap_err();
        assert_eq!(access_denied.raw_os_error(), Some(5));
        assert_eq!(access_denied.kind(), io::ErrorKind::PermissionDenied);

        let not_found = hresult_to_io_error(HRESULT_FILE_NOT_FOUND);
        assert_eq!(not_found.raw_os_error(), Some(2));
        assert_eq!(not_found.kind(), io::ErrorKind::NotFound);

        // Non-Win32 HRESULTs (and zero-code Win32 prefix) preserve the hex HRESULT message.
        let sq_full = hresult_to_io_error(IORING_E_SUBMISSION_QUEUE_FULL);
        assert_eq!(sq_full.raw_os_error(), None);
        assert_eq!(sq_full.kind(), io::ErrorKind::Other);
        assert!(sq_full.to_string().contains("0x80460003"));

        let zero_win32 = hresult_to_io_error(0x8007_0000_u32.cast_signed());
        assert_eq!(zero_win32.raw_os_error(), None);
        assert_eq!(zero_win32.kind(), io::ErrorKind::Other);
        assert!(zero_win32.to_string().contains("0x80070000"));

        // `dispatch_cqes` uses the same conversion for failed CQEs and maps HANDLE_EOF to Ok(0).
        let handle = Arc::new(OwnedFileHandle(ptr::null_mut()));
        let op_err = IoRingOpState::acquire(MemoryGuard::default(), Arc::clone(&handle));
        let cqe_err = IoRingCqe {
            user_data: op_err.as_ptr().addr(),
            result_code: E_ACCESSDENIED,
            information: 0,
        };
        assert!(IoRingEngine::dispatch_cqes(&[(cqe_err, Some(op_err))]));
        // SAFETY: Caller ref keeps `op_err` alive.
        let op_err_ref = unsafe { &*op_err.as_ptr() };
        assert_eq!(op_err_ref.state.load(Ordering::Acquire), IORING_COMPLETED);
        // SAFETY: Synchronized via `Acquire` above; caller owns the result slot.
        let err_res = unsafe { (*op_err_ref.result.get()).take() }.unwrap().unwrap_err();
        assert_eq!(err_res.raw_os_error(), Some(5));
        assert_eq!(err_res.kind(), io::ErrorKind::PermissionDenied);
        // SAFETY: Releasing caller ref on `op_err`.
        unsafe {
            IoRingOpState::release(op_err);
        }

        let op_eof = IoRingOpState::acquire(MemoryGuard::default(), handle);
        let cqe_eof = IoRingCqe {
            user_data: op_eof.as_ptr().addr(),
            result_code: HRESULT_ERROR_HANDLE_EOF.cast_signed(),
            information: 0,
        };
        assert!(IoRingEngine::dispatch_cqes(&[(cqe_eof, Some(op_eof))]));
        // SAFETY: Caller ref keeps `op_eof` alive.
        let op_eof_ref = unsafe { &*op_eof.as_ptr() };
        assert_eq!(op_eof_ref.state.load(Ordering::Acquire), IORING_COMPLETED);
        // SAFETY: Synchronized via `Acquire` above; caller owns the result slot.
        let eof_res = unsafe { (*op_eof_ref.result.get()).take() }.unwrap().unwrap();
        assert_eq!(eof_res, 0);
        // SAFETY: Releasing caller ref on `op_eof`.
        unsafe {
            IoRingOpState::release(op_eof);
        }
    }
}
