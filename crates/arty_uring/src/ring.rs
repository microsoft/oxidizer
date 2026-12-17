// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Strict-invariant `io_uring` ring state machine (`UringContext`, `UringDriver`)
//! supporting `READV`/`WRITEV`, `READ_FIXED`/`WRITE_FIXED`, `PBUF_RING`
//! (`RawBlockHeader`), `SEND_ZC` (`SameBatch` & `SeparateBatch`), and `ASYNC_CANCEL`.

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::task::{Context, Poll, Wake, Waker};

use arty::io::ContextHandle;
use arty_io_core::{Cycle, Driver, DriverError, DriverOptions, DriverRole, IoContext};
use arty_io_slab::{RecvPool, SlabRegistry};
use bytesbuf::{BytesBuf, MemoryGuard};
use parking_lot::{Condvar, Mutex};
use rallocator::pinned::PinnedSlabPool;
use thread_aware::{Thread, ThreadAware};

/// CQE flag indicating a provided buffer ID was selected from `PBUF_RING`.
pub(crate) const IORING_CQE_F_BUFFER: u32 = 1 << 0;
/// CQE flag indicating more CQEs will follow for this SQE (e.g. `SEND_ZC` stage 1).
pub(crate) const IORING_CQE_F_MORE: u32 = 1 << 1;
/// CQE flag indicating final zero-copy notification (`SEND_ZC` stage 2 — kernel released buffers).
pub(crate) const IORING_CQE_F_NOTIF: u32 = 1 << 3;

/// Controls delivery timing of `SEND_ZC`'s stage-2 `IORING_CQE_F_NOTIF` CQE.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum SendZcOrder {
    /// Stage 1 (`F_MORE`) and Stage 2 (`F_NOTIF`) arrive in the same CQ drain batch.
    #[default]
    SameBatch,
    /// Stage 1 (`F_MORE`) arrives immediately; Stage 2 (`F_NOTIF`) is deferred until
    /// a subsequent driver cycle or [`UringContext::flush_deferred_notifs`], verifying
    /// that `MemoryGuard` keeps payload memory pinned across batches!
    SeparateBatch,
}

/// Configuration options for [`UringContext`].
#[derive(Clone, Copy, Debug)]
pub struct UringOptions {
    /// Slot size of the fixed-buffer & `PBUF_RING` [`PinnedSlabPool`].
    pub slot_size: usize,
    /// Number of slots in the fixed-buffer [`PinnedSlabPool`].
    pub slot_count: usize,
    /// Delivery ordering for `SEND_ZC` stage-2 `IORING_CQE_F_NOTIF` completions.
    pub send_zc_order: SendZcOrder,
}

impl Default for UringOptions {
    fn default() -> Self {
        Self {
            slot_size: 64 * 1024,
            slot_count: 128,
            send_zc_order: SendZcOrder::SameBatch,
        }
    }
}

/// Diagnostic counters proving each `io_uring` mode and lifecycle invariant executed.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct UringStats {
    /// Number of `READV` / `WRITEV` ops.
    pub vectored_ops: u64,
    /// Number of `READ_FIXED` / `WRITE_FIXED` ops matched in `SlabRegistry`.
    pub fixed_ops: u64,
    /// Number of `PBUF_RING` receives served via `RawBlockHeader`.
    pub pbuf_ring_recvs: u64,
    /// Number of `SEND_ZC` stage-1 (`F_MORE`) completions delivered.
    pub send_zc_stage1: u64,
    /// Number of `SEND_ZC` stage-2 (`F_NOTIF`) completions delivered (`MemoryGuard` released).
    pub send_zc_notifs: u64,
    /// Number of `ASYNC_CANCEL` submissions processed.
    pub async_cancels: u64,
    /// Number of `SEND_ZC` buffers currently still pinned awaiting `F_NOTIF`.
    pub send_zc_pinned_inflight: usize,
}

#[derive(Default)]
pub(crate) struct UringStatsAtomic {
    pub(crate) vectored_ops: AtomicU64,
    pub(crate) fixed_ops: AtomicU64,
    pub(crate) pbuf_ring_recvs: AtomicU64,
    pub(crate) send_zc_stage1: AtomicU64,
    pub(crate) send_zc_notifs: AtomicU64,
    pub(crate) async_cancels: AtomicU64,
    pub(crate) send_zc_pinned_inflight: AtomicUsize,
}

/// One CQE produced by the `io_uring` engine.
#[derive(Clone, Copy, Debug)]
pub(crate) struct UringCqe {
    pub(crate) user_data: u64,
    pub(crate) res: i32,
    pub(crate) flags: u32,
}

struct InFlightOp {
    /// Non-generic `MemoryGuard` pinning payload blocks until terminal CQE (`F_NOTIF` for `SEND_ZC`).
    guard: Option<MemoryGuard>,
    /// Optional provided buffer selected from `PBUF_RING` handed to caller on CQE.
    pbuf: Option<BytesBuf>,
    /// Waker waiting for stage-1 (or terminal) completion.
    waker: Option<Waker>,
    /// Stage-1 result delivered to the Future.
    stage1_result: Option<io::Result<(usize, Option<BytesBuf>)>>,
    /// True once the caller's Future has consumed `stage1_result`.
    stage1_delivered: bool,
    /// True if awaiting stage-2 `IORING_CQE_F_NOTIF` after stage-1 completed.
    awaiting_notif: bool,
    /// True if the future was cancelled via `ASYNC_CANCEL`.
    cancelled: bool,
}

struct RingQueueState {
    cq: VecDeque<UringCqe>,
    deferred_notifs: VecDeque<UringCqe>,
    inflight: HashMap<u64, InFlightOp>,
    woken: bool,
}

struct IoWqState {
    tasks: VecDeque<Box<dyn FnOnce() + Send>>,
    shutdown: bool,
}

/// Portable `io-wq` worker pool (mirroring Linux `io_uring`'s `io-wq` kernel
/// workers) so non-Linux SQE execution never starves Arty's blocking pool.
struct IoWq {
    state: Mutex<IoWqState>,
    cv: Condvar,
    threads: Mutex<Vec<std::thread::JoinHandle<()>>>,
}

impl IoWq {
    fn new(worker_count: usize) -> Arc<Self> {
        let wq = Arc::new(Self {
            state: Mutex::new(IoWqState {
                tasks: VecDeque::new(),
                shutdown: false,
            }),
            cv: Condvar::new(),
            threads: Mutex::new(Vec::with_capacity(worker_count)),
        });
        let mut handles = Vec::with_capacity(worker_count);
        for i in 0..worker_count {
            let bg = Arc::clone(&wq);
            if let Ok(h) = std::thread::Builder::new()
                .name(format!("arty-uring-iowq-{i}"))
                .spawn(move || {
                    loop {
                        let task = {
                            let mut st = bg.state.lock();
                            while st.tasks.is_empty() && !st.shutdown {
                                bg.cv.wait(&mut st);
                            }
                            if let Some(t) = st.tasks.pop_front() {
                                t
                            } else if st.shutdown {
                                break;
                            } else {
                                continue;
                            }
                        };
                        task();
                    }
                })
            {
                handles.push(h);
            }
        }
        *wq.threads.lock() = handles;
        wq
    }

    fn submit(&self, f: impl FnOnce() + Send + 'static) {
        let mut st = self.state.lock();
        st.tasks.push_back(Box::new(f));
        self.cv.notify_one();
    }

    fn shutdown(&self) {
        {
            let mut st = self.state.lock();
            st.shutdown = true;
            self.cv.notify_all();
        }
        let handles = std::mem::take(&mut *self.threads.lock());
        for h in handles {
            let _ = h.join();
        }
    }
}

pub(crate) struct UringShared {
    pub(crate) options: UringOptions,
    pub(crate) slab_pool: PinnedSlabPool,
    pub(crate) pbuf_ring: RecvPool,
    /// Maps `(ptr, len)` -> fixed buffer `buf_index: u16` for `READ_FIXED` / `WRITE_FIXED`.
    pub(crate) fixed_registry: SlabRegistry<u16>,
    pub(crate) stats: UringStatsAtomic,
    next_user_data: AtomicU64,
    closed: AtomicBool,
    owner_waker: Mutex<Option<Waker>>,
    queue: Mutex<RingQueueState>,
    cv: Condvar,
    iowq: Arc<IoWq>,
}

impl UringShared {
    pub(crate) fn submit_iowq(&self, f: impl FnOnce() + Send + 'static) {
        self.iowq.submit(f);
    }
    pub(crate) fn next_id(&self) -> u64 {
        self.next_user_data.fetch_add(1, Ordering::Relaxed)
    }

    pub(crate) fn register_inflight(&self, user_data: u64, guard: Option<MemoryGuard>, pbuf: Option<BytesBuf>) {
        let mut q = self.queue.lock();
        q.inflight.insert(
            user_data,
            InFlightOp {
                guard,
                pbuf,
                waker: None,
                stage1_result: None,
                stage1_delivered: false,
                awaiting_notif: false,
                cancelled: false,
            },
        );
    }

    /// Posts a CQE into the completion queue and wakes waiting tasks/driver.
    pub(crate) fn push_cqe(&self, cqe: UringCqe) {
        {
            let mut q = self.queue.lock();
            q.cq.push_back(cqe);
            q.woken = true;
            self.cv.notify_one();
        }
        self.drain_cq();
        let owner = self.owner_waker.lock().clone();
        if let Some(w) = owner {
            w.wake();
        }
    }

    /// Defers a `SEND_ZC` stage-2 `F_NOTIF` CQE when `SendZcOrder::SeparateBatch` is active.
    pub(crate) fn push_deferred_notif(&self, cqe: UringCqe) {
        let mut q = self.queue.lock();
        q.deferred_notifs.push_back(cqe);
    }

    /// Submits an `IORING_OP_ASYNC_CANCEL` for `target_user_data`.
    pub(crate) fn submit_async_cancel(&self, target_user_data: u64) {
        self.stats.async_cancels.fetch_add(1, Ordering::Relaxed);
        let mut q = self.queue.lock();
        if let Some(entry) = q.inflight.get_mut(&target_user_data) {
            entry.cancelled = true;
            entry.waker = None;
        }
        // Emit `-ECANCELED` (125 on Linux) for pending non-completed operations.
        q.cq.push_back(UringCqe {
            user_data: target_user_data,
            res: -125,
            flags: 0,
        });
        q.woken = true;
        self.cv.notify_one();
    }

    /// Moves all deferred `SEND_ZC` `IORING_CQE_F_NOTIF` CQEs into the live CQ and drains them.
    pub(crate) fn flush_deferred_notifs(&self) -> usize {
        let moved = {
            let mut q = self.queue.lock();
            let count = q.deferred_notifs.len();
            while let Some(cqe) = q.deferred_notifs.pop_front() {
                q.cq.push_back(cqe);
            }
            count
        };
        self.drain_cq();
        moved
    }

    /// Drains all queued CQEs, applying strict `io_uring` `F_MORE`/`F_NOTIF`/`MemoryGuard` semantics.
    pub(crate) fn drain_cq(&self) {
        let mut wakers_to_wake = Vec::new();
        {
            let mut q = self.queue.lock();
            while let Some(cqe) = q.cq.pop_front() {
                if (cqe.flags & IORING_CQE_F_NOTIF) != 0 {
                    // Stage-2 SEND_ZC completion: kernel released payload buffers -> drop MemoryGuard!
                    let remove_now = if let Some(entry) = q.inflight.get_mut(&cqe.user_data) {
                        entry.guard = None;
                        entry.awaiting_notif = false;
                        self.stats.send_zc_notifs.fetch_add(1, Ordering::Relaxed);
                        self.stats.send_zc_pinned_inflight.fetch_sub(1, Ordering::Relaxed);
                        entry.stage1_delivered || entry.cancelled
                    } else {
                        false
                    };
                    if remove_now {
                        q.inflight.remove(&cqe.user_data);
                    }
                    continue;
                }

                let has_more = (cqe.flags & IORING_CQE_F_MORE) != 0;
                if has_more {
                    // Stage-1 SEND_ZC completion: deliver byte count to caller, KEEP `MemoryGuard` pinned!
                    if let Some(entry) = q.inflight.get_mut(&cqe.user_data) {
                        self.stats.send_zc_stage1.fetch_add(1, Ordering::Relaxed);
                        self.stats.send_zc_pinned_inflight.fetch_add(1, Ordering::Relaxed);
                        entry.awaiting_notif = true;
                        let out = if cqe.res >= 0 {
                            Ok((usize::try_from(cqe.res).expect("res >= 0"), None))
                        } else {
                            Err(io::Error::from_raw_os_error(-cqe.res))
                        };
                        entry.stage1_result = Some(out);
                        if let Some(w) = entry.waker.take() {
                            wakers_to_wake.push(w);
                        }
                    }
                } else {
                    // Terminal single-stage completion (or ASYNC_CANCEL terminal CQE).
                    let remove_now = if let Some(entry) = q.inflight.get_mut(&cqe.user_data) {
                        if entry.awaiting_notif {
                            false
                        } else {
                            entry.guard = None;
                            if entry.cancelled {
                                true
                            } else {
                                let pbuf = entry.pbuf.take();
                                let out = if cqe.res >= 0 {
                                    Ok((usize::try_from(cqe.res).expect("res >= 0"), pbuf))
                                } else {
                                    Err(io::Error::from_raw_os_error(-cqe.res))
                                };
                                entry.stage1_result = Some(out);
                                if let Some(w) = entry.waker.take() {
                                    wakers_to_wake.push(w);
                                }
                                false
                            }
                        }
                    } else {
                        false
                    };
                    if remove_now {
                        q.inflight.remove(&cqe.user_data);
                    }
                }
            }
        }
        for w in wakers_to_wake {
            w.wake();
        }
    }

    pub(crate) fn poll_op(
        &self,
        user_data: u64,
        cx: &Context<'_>,
    ) -> Poll<io::Result<(usize, Option<BytesBuf>)>> {
        self.drain_cq();
        let mut q = self.queue.lock();
        if let Some(entry) = q.inflight.get_mut(&user_data) {
            if let Some(res) = entry.stage1_result.take() {
                entry.stage1_delivered = true;
                if !entry.awaiting_notif {
                    q.inflight.remove(&user_data);
                }
                return Poll::Ready(res);
            }
            entry.waker = Some(cx.waker().clone());
            Poll::Pending
        } else {
            Poll::Ready(Err(io::Error::new(io::ErrorKind::Interrupted, "io_uring operation cancelled")))
        }
    }
}

/// Future awaiting one `io_uring` SQE completion.
///
/// Dropping before stage-1 completion submits `IORING_OP_ASYNC_CANCEL` while
/// retaining `MemoryGuard` until the terminal CQE arrives.
pub(crate) struct UringOpFuture {
    shared: Arc<UringShared>,
    user_data: u64,
    completed: bool,
}

impl UringOpFuture {
    pub(crate) fn new(shared: Arc<UringShared>, user_data: u64) -> Self {
        Self {
            shared,
            user_data,
            completed: false,
        }
    }
}

impl Future for UringOpFuture {
    type Output = io::Result<(usize, Option<BytesBuf>)>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        match self.shared.poll_op(self.user_data, cx) {
            Poll::Ready(res) => {
                self.completed = true;
                Poll::Ready(res)
            }
            Poll::Pending => Poll::Pending,
        }
    }
}

impl Drop for UringOpFuture {
    fn drop(&mut self) {
        if !self.completed {
            self.shared.submit_async_cancel(self.user_data);
            self.shared.drain_cq();
        }
    }
}

/// Arty [`IoContext`] for `io_uring`.
#[derive(Clone)]
pub struct UringContext {
    options: UringOptions,
    shared: Option<Arc<UringShared>>,
}

impl fmt::Debug for UringContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UringContext")
            .field("attached", &self.shared.is_some())
            .field("options", &self.options)
            .finish()
    }
}

impl ThreadAware for UringContext {
    fn relocate(&mut self, _source: Option<&Thread>, _destination: &Thread) {}
}

impl UringContext {
    /// Retrieves or initializes [`UringContext`] with default [`UringOptions`].
    pub fn from_task(cx: &arty::task::Context) -> io::Result<ContextHandle<Self>> {
        Self::from_task_with_options(cx, UringOptions::default())
    }

    /// Retrieves or initializes [`UringContext`] with explicit [`UringOptions`].
    pub fn from_task_with_options(cx: &arty::task::Context, options: UringOptions) -> io::Result<ContextHandle<Self>> {
        cx.io().context::<Self>(move || Ok(options)).map_err(io::Error::other)
    }

    pub(crate) fn shared(&self) -> io::Result<&Arc<UringShared>> {
        self.shared
            .as_ref()
            .ok_or_else(|| io::Error::other("UringContext is not attached to an Arty worker driver"))
    }

    /// Returns the registered fixed-buffer [`PinnedSlabPool`].
    pub fn slab_pool(&self) -> io::Result<PinnedSlabPool> {
        Ok(self.shared()?.slab_pool.clone())
    }

    /// Returns current `io_uring` diagnostic statistics.
    pub fn stats(&self) -> io::Result<UringStats> {
        let s = self.shared()?;
        Ok(UringStats {
            vectored_ops: s.stats.vectored_ops.load(Ordering::Relaxed),
            fixed_ops: s.stats.fixed_ops.load(Ordering::Relaxed),
            pbuf_ring_recvs: s.stats.pbuf_ring_recvs.load(Ordering::Relaxed),
            send_zc_stage1: s.stats.send_zc_stage1.load(Ordering::Relaxed),
            send_zc_notifs: s.stats.send_zc_notifs.load(Ordering::Relaxed),
            async_cancels: s.stats.async_cancels.load(Ordering::Relaxed),
            send_zc_pinned_inflight: s.stats.send_zc_pinned_inflight.load(Ordering::Relaxed),
        })
    }

    /// Flushes any deferred `SEND_ZC` stage-2 `IORING_CQE_F_NOTIF` CQEs (relevant
    /// under [`SendZcOrder::SeparateBatch`]) and releases their `MemoryGuard`s.
    pub fn flush_deferred_notifs(&self) -> io::Result<usize> {
        Ok(self.shared()?.flush_deferred_notifs())
    }

    /// Submits a raw pending operation pinned by `guard` solely for testing
    /// `ASYNC_CANCEL` + `MemoryGuard` lifetime invariants under cancellation.
    pub fn submit_cancellable_probe(&self, guard: MemoryGuard) -> io::Result<impl Future<Output = io::Result<usize>> + Send> {
        let shared = Arc::clone(self.shared()?);
        let id = shared.next_id();
        shared.register_inflight(id, Some(guard), None);
        let fut = UringOpFuture::new(shared, id);
        Ok(async move {
            let (n, _) = fut.await?;
            Ok(n)
        })
    }
}

impl IoContext for UringContext {
    type ContextOptions = UringOptions;
    type Driver = UringDriver;

    fn new(options: Self::ContextOptions) -> Self {
        Self { options, shared: None }
    }

    fn driver(&mut self, options: DriverOptions) -> Result<Self::Driver, DriverError> {
        let slab_pool =
            PinnedSlabPool::new(self.options.slot_size, self.options.slot_count).map_err(DriverError::from_source)?;
        let pbuf_pool =
            PinnedSlabPool::new(self.options.slot_size, self.options.slot_count).map_err(DriverError::from_source)?;
        let fixed_registry = SlabRegistry::<u16>::new();
        let _ = fixed_registry
            .register_pool(&slab_pool, 0)
            .ok_or_else(|| DriverError::from_message("fixed_registry full"))?;
        let shared = Arc::new(UringShared {
            options: self.options,
            slab_pool,
            pbuf_ring: RecvPool::new(pbuf_pool),
            fixed_registry,
            stats: UringStatsAtomic::default(),
            next_user_data: AtomicU64::new(1),
            closed: AtomicBool::new(false),
            owner_waker: Mutex::new(Some(options.owner_waker().clone())),
            queue: Mutex::new(RingQueueState {
                cq: VecDeque::new(),
                deferred_notifs: VecDeque::new(),
                inflight: HashMap::new(),
                woken: false,
            }),
            cv: Condvar::new(),
            iowq: IoWq::new(4),
        });
        self.shared = Some(Arc::clone(&shared));
        Ok(UringDriver {
            shared,
            role: options.role(),
        })
    }
}

struct UringWaker {
    shared: Arc<UringShared>,
}

impl Wake for UringWaker {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        let mut q = self.shared.queue.lock();
        q.woken = true;
        self.shared.cv.notify_one();
    }
}

/// Worker-local `io_uring` [`Driver`].
pub struct UringDriver {
    shared: Arc<UringShared>,
    role: DriverRole,
}

impl fmt::Debug for UringDriver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UringDriver")
            .field("role", &self.role)
            .finish_non_exhaustive()
    }
}

impl Driver for UringDriver {
    fn waker(&self) -> Waker {
        Waker::from(Arc::new(UringWaker {
            shared: Arc::clone(&self.shared),
        }))
    }

    fn execute_cycle(&mut self, cycle: &mut Cycle) -> Result<(), DriverError> {
        self.shared.drain_cq();
        if self.role == DriverRole::Primary && !cycle.max_wait().is_zero() {
            let mut q = self.shared.queue.lock();
            if q.cq.is_empty() && !q.woken {
                let _ = self.shared.cv.wait_for(&mut q, cycle.max_wait());
            }
            q.woken = false;
            drop(q);
            self.shared.drain_cq();
        }
        Ok(())
    }

    fn shutdown(self) -> Result<(), DriverError> {
        self.shared.closed.store(true, Ordering::Release);
        let _ = self.shared.flush_deferred_notifs();
        {
            let mut q = self.shared.queue.lock();
            q.woken = true;
            self.shared.cv.notify_all();
        }
        self.shared.iowq.shutdown();
        Ok(())
    }
}
