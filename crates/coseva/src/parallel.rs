// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Parse a whole in-memory document across several threads.
//!
//! Use this module when the document is already in memory, you want all of it,
//! and one thread is the bottleneck. A network or compressed source can instead
//! be limited by I/O or decompression. Threads help when input is available
//! faster than a serial parse, such as a memory-mapped file, data in page
//! cache, or bulk reprocessing. If you parse many files at once, run one parser
//! per file because [`SliceReader`], [`ByteRecord`], and [`Error`] already
//! implement [`Send`].
//!
//! The `parallel_scaling` benchmark group in `benches/parallel_phases.rs`
//! compares all four entry points at 1, 2, 4, 8, and 16 requested threads. It
//! tests uniform and skewed 8, 32, and 64 MiB numeric, prose, and wide inputs.
//! It runs through Criterion and the allocation probe. See that file and
//! `docs/PERF.md` for commands. Results depend on the input, consumer,
//! hardware, and system load, so more threads do not imply higher throughput.
//!
//! # Two paths, and which to use
//!
//! This module provides two paths with different trade-offs.
//!
//! The borrowed path passes borrowed records to your callback on the worker
//! thread that parsed them. Nothing is copied into an owned record and nothing
//! crosses a channel. Because your callback runs on several threads at once, it
//! must be [`Sync`], and records arrive in no guaranteed order.
//!
//! If you want to reduce a document (for example, a sum, a count, or a
//! histogram), use [`ParallelParser::fold`]. It gives each worker its own
//! accumulator and touches no shared memory in the hot loop. If you want a side
//! effect per record, such as a filter that writes matches, use
//! [`ParallelParser::for_each_record`]. Writing a reduction on
//! `for_each_record` with one shared counter makes this path slower than serial
//! parsing, which is why `fold` exists.
//!
//! [`ParallelParser::for_each_batch`] delivers owned records to the calling
//! thread in document order. Use it to build an ordered `Vec` or to drive a
//! consumer that is not [`Sync`]. [`ParallelParser::byte_records`] wraps it to
//! collect every record. Ownership and ordering carry a cost: workers copy
//! every field and send records through a bounded queue per worker.
//!
//! # Threading threshold
//!
//! Threads add overhead, so the
//! [threshold](ParallelParserBuilder::parallel_threshold) keeps documents
//! smaller than 32 MiB on the calling thread by default. Before tuning the
//! threshold, compare serial and parallel parsing on the same workload. The
//! crossover depends on core count and system load.
//!
//! ```
//! # #[cfg(feature = "parallel")] {
//! use coseva::config::ParseOptions;
//! use coseva::format::Csv;
//! use coseva::parallel::ParallelParser;
//!
//! let document = "city,pop\nBoston,650706\nDenver,715522\n";
//! // Thread unconditionally, ignoring the size threshold, for the example.
//! let parser = ParallelParser::<Csv>::builder(ParseOptions::new())
//!     .parallel_threshold(0)
//!     .build()
//!     .expect("valid parallel configuration");
//!
//! // Each worker sums into its own u64; combine the per-worker sums at the end.
//! let subtotals = parser.fold::<u64, _, _, coseva::Error>(
//!     document.as_bytes(),
//!     || 0,
//!     |sum, record| {
//!         *sum += record.parse::<u64>(1)?.unwrap_or(0);
//!         Ok(())
//!     },
//! )?;
//!
//! assert_eq!(subtotals.into_iter().sum::<u64>(), 1_366_228);
//! # }
//! # Ok::<(), coseva::Error>(())
//! ```
//!
//! # How it works
//!
//! Each worker is a [`SliceReader`] over the whole input, seeked to a record
//! boundary and stopped at the next boundary. Nothing in the scanning kernels
//! knows about this module. Records carry absolute byte offsets, physical
//! lines, and record indices with no fixup step.
//!
//! The boundary pass scans the input while tracking quote state and emits exact
//! split points at record starts. Because the scan is exact rather than
//! heuristic, values that contain line endings need no opt-out. The scan
//! classifies 64 bytes at a time into bit masks. It uses prefix XOR for quoted
//! regions and population counts for line and record numbers.
//!
//! The scanner cuts the input into one segment per chunk and summarizes each
//! segment as if it began outside quotes. Any thread can summarize segments in
//! any order. Folding the summaries in order recovers the true quote state at
//! each segment and the exact split points. A dedicated thread summarizes
//! segments from the front, and idle workers summarize the next unclaimed
//! segment. A chunk becomes ready as soon as its end split is known. Parsing
//! starts after the first chunk boundary rather than after the full scan.
//!
//! On the borrowed path, workers claim chunks from a shared cursor. An uneven
//! document, such as a run of long quoted fields on one thread, balances across
//! workers instead of stranding a chunk. On the owned path, the consumer reads
//! worker queues in chunk order to keep document order. An expensive run of
//! chunks therefore stalls the worker holding them.
//!
//! On the borrowed path, a worker parses its chunk and runs the callback in
//! place. The only shared state is the callback, the chunk cursor, and one
//! atomic holding the earliest failure. The owned path adds a bounded queue per
//! worker because escaped fields live in worker scratch space and only owned
//! records can cross threads safely. The consumer drains those queues in order.
//! On both paths, peak memory depends on thread count and work unit size, never
//! on document size.
//!
//! # Ordering and errors
//!
//! [`ParallelParser::for_each_batch`] delivers batches in document order. The
//! consumer drains chunks in order, so it sees the same records as
//! [`SliceReader`] in the same order without a reorder buffer.
//! [`ParallelParser::for_each_record`] gives no order guarantee. That freedom
//! lets a worker run the callback as soon as it parses a record.
//!
//! Both paths report a deterministic failure. Chunks starting before the
//! earliest failure remain eligible so an earlier error cannot be hidden.
//! Workers abandon any chunk at or after that failure offset.
//!
//! Side effects on the unordered path are not exact. Because workers run
//! concurrently, another worker can run the callback for records after the
//! reported failure. After a framing error such as a stray quote, those records
//! can even be fragments of a quoted field that serial parsing never yields.
//! The failure fence stops only callbacks that did not start before the failure
//! became known. If side effects must stop at the exact failure, use
//! [`ParallelParser::for_each_batch`].
//!
//! If a callback or worker panics, the calling thread resumes that panic with
//! its original payload after every worker stops. On the unordered path, the
//! panicking worker fences off the whole document as it unwinds, so no new
//! callback starts after that.
//!
//! # Formats this can split
//!
//! Splitting relies on quote counting, so it is exact only when a quote byte
//! always means a quote. The parser rejects formats where that rule fails. It
//! rejects formats with comments, an escape style other than
//! [`Escape::DoubleQuote`], disabled quoting, bare quotes in unquoted fields,
//! skipped blank records, or a multi-byte separator. The parser returns a
//! configuration error instead of falling back silently, so you know when
//! parallel parsing is unavailable.
//!
//! [`Escape::DoubleQuote`]: crate::config::Escape::DoubleQuote

use core::marker::PhantomData;
use core::mem;
use core::num::NonZeroUsize;
#[cfg(not(test))]
use core::sync::atomic::{AtomicBool as OwnerBool, AtomicUsize as OwnerUsize, fence};
use core::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::{self, ScopedJoinHandle};
use std::{io, panic};

use coseva_unsafe::sync::{DisjointVecBuilder, SpscReceiver, SpscSender, SpscTryRecvError, spsc_channel};

use crate::byte_record::ByteRecord;
use crate::config::{BlankRecords, Escape, FieldCount, FormatOptions, Headers, ParseOptions};
use crate::error::{Error, ErrorKind};
use crate::format::{CsvFormat, Dynamic, StaticFormat};
use crate::record::Record;
use crate::stream::adapters::SliceReader;

pub(crate) mod split;
pub(crate) mod unordered;

#[cfg(test)]
mod owner_model;
#[cfg(test)]
use owner_model::{AtomicBool as OwnerBool, AtomicUsize as OwnerUsize, fence};
use split::{AbandonOnUnwind, Boundary, Splits};

/// Chunks to cut per thread.
///
/// Cutting more chunks than threads absorbs an uneven document. A chunk with
/// long records does not stall the share of a whole thread. Each chunk costs
/// one seek and one batch flush, so this count can be generous.
const CHUNKS_PER_THREAD: usize = 16;

/// Batches a worker can run ahead of the consumer.
const QUEUE_DEPTH: usize = 4;

/// Records in one batch, unless the caller specifies another value.
const DEFAULT_BATCH_RECORDS: usize = 4_096;

/// Byte size below which parsing stays on the calling thread.
///
/// Tune the default for a workload with [`ParallelParser::parallel_threshold`].
const DEFAULT_PARALLEL_THRESHOLD_BYTES: usize = 32 << 20;

#[cfg(test)]
std::thread_local! {
    static INJECT_WORKER_BUILD_FAILURE: core::cell::Cell<bool> = const { core::cell::Cell::new(false) };
    static INJECT_WORKER_PANIC: core::cell::Cell<bool> = const { core::cell::Cell::new(false) };
    static INJECT_SPAWN_PANIC: core::cell::Cell<bool> = const { core::cell::Cell::new(false) };
    static INJECT_ASSEMBLY_PANIC: core::cell::Cell<bool> = const { core::cell::Cell::new(false) };
}

#[cfg(test)]
fn injected_build_failure() -> Option<Error> {
    INJECT_WORKER_BUILD_FAILURE
        .get()
        .then(|| Error::detailed(ErrorKind::Configuration, "injected worker build failure"))
}

#[cfg(test)]
std::thread_local! {
    static SPLIT_STORAGE: core::cell::Cell<Option<usize>> = const { core::cell::Cell::new(None) };
    static COLLECT_STORAGE: core::cell::Cell<Option<usize>> = const { core::cell::Cell::new(None) };
    static BATCH_PUSH_REALLOCATIONS: core::cell::Cell<usize> = const { core::cell::Cell::new(0) };
    static ORDERED_FINAL_STATE: core::cell::Cell<Option<(usize, bool, bool)>> = const { core::cell::Cell::new(None) };
    static SPAWNED_THREADS: core::cell::Cell<usize> = const { core::cell::Cell::new(0) };
    static COLLECT_LENGTH_READS: core::cell::Cell<usize> = const { core::cell::Cell::new(0) };
}

/// The payload of an injected worker panic.
#[cfg(test)]
#[derive(Debug)]
struct InjectedPanic;

#[cfg(test)]
fn injected_panic() {
    if INJECT_WORKER_PANIC.get() {
        panic::panic_any(InjectedPanic);
    }
}

/// Message that a worker sends to its consumer.
#[derive(Debug)]
enum Message {
    /// A batch of records, in document order within its chunk.
    /// When `chunk_done` is `true`, this is the final batch of the chunk.
    Batch { batch: Batch, chunk_done: bool },
    /// The chunk parsed cleanly and had no trailing batch to carry the flag.
    ChunkDone,
    /// The chunk failed, and no further message for it follows.
    Failed(Error),
}

enum BatchDisposition {
    Reuse(Batch),
    Stop,
}

#[derive(Debug, Default)]
struct Batch(Vec<ByteRecord>);

impl Batch {
    #[cfg(test)]
    fn new() -> Self {
        Self(Vec::new())
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.0.len()
    }

    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    fn push(&mut self, record: ByteRecord) {
        #[cfg(test)]
        let capacity = self.0.capacity();
        self.0.push(record);
        #[cfg(test)]
        if self.0.capacity() != capacity {
            BATCH_PUSH_REALLOCATIONS.set(BATCH_PUSH_REALLOCATIONS.get() + 1);
        }
    }
}

#[derive(Clone, Copy)]
enum ChunkEnd<'input> {
    Boundary(usize),
    Document(&'input [u8]),
}

impl ChunkEnd<'_> {
    const fn offset(self) -> usize {
        match self {
            Self::Boundary(end) => end,
            Self::Document(input) => input.len(),
        }
    }

    const fn reached(self, record_end: usize) -> bool {
        record_end >= self.offset()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct WorkerCount(NonZeroUsize);

impl WorkerCount {
    fn requested(threads: NonZeroUsize) -> Self {
        Self(threads)
    }

    pub(super) fn get(self) -> usize {
        self.0.get()
    }

    fn is_single(self) -> bool {
        self.0 == NonZeroUsize::MIN
    }
}

struct WorkerChannel {
    sender: SpscSender<Message>,
    receiver: SpscReceiver<Message>,
    returns: SpscSender<Batch>,
    recycled: SpscReceiver<Batch>,
}

const UNASSIGNED_OWNER: usize = usize::MAX;

/// Lock-free chunk-to-worker ownership table with condvar fallback when the
/// consumer overtakes worker assignment.
struct ChunkOwners {
    slots: Box<[OwnerUsize]>,
    active_workers: AtomicUsize,
    closed: OwnerBool,
    waiting_chunk: OwnerUsize,
    wait_lock: Mutex<()>,
    wait_cv: Condvar,
    #[cfg(test)]
    wait_locks: AtomicUsize,
    #[cfg(test)]
    wait_observer: std::sync::OnceLock<std::sync::mpsc::Sender<usize>>,
}

impl ChunkOwners {
    fn new(max_chunks: usize, workers: usize) -> Self {
        let mut slots = Vec::with_capacity(max_chunks);
        for _ in 0..max_chunks {
            slots.push(OwnerUsize::new(UNASSIGNED_OWNER));
        }
        Self {
            slots: slots.into_boxed_slice(),
            active_workers: AtomicUsize::new(workers),
            closed: OwnerBool::new(workers == 0),
            waiting_chunk: OwnerUsize::new(usize::MAX),
            wait_lock: Mutex::new(()),
            wait_cv: Condvar::new(),
            #[cfg(test)]
            wait_locks: AtomicUsize::new(0),
            #[cfg(test)]
            wait_observer: std::sync::OnceLock::new(),
        }
    }

    #[inline]
    // #[gamma::skip(fn_value.unit, parameter.default_shadow, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
    fn assign(&self, chunk: usize, worker: usize) {
        // #[gamma::skip(expr.decrement, expr.increment, stmt.delete_call, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
        self.slots[chunk].store(worker, Ordering::Release);
        fence(Ordering::SeqCst);
        // #[gamma::skip(cond.always_false, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
        if self.waiting_chunk.load(Ordering::Relaxed) == chunk {
            let _guard = self.wait_lock.lock().unwrap_or_else(PoisonError::into_inner);
            #[cfg(test)]
            self.wait_locks.fetch_add(1, Ordering::Relaxed);
            // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
            self.wait_cv.notify_all();
        }
    }

    // #[gamma::skip(fn_value.unit, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
    fn close_all(&self) {
        // #[gamma::skip(literal.bool_flip, stmt.delete_call, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
        self.closed.store(true, Ordering::Release);
        fence(Ordering::SeqCst);
        if self.waiting_chunk.load(Ordering::Relaxed) != usize::MAX {
            let _guard = self.wait_lock.lock().unwrap_or_else(PoisonError::into_inner);
            #[cfg(test)]
            self.wait_locks.fetch_add(1, Ordering::Relaxed);
            self.wait_cv.notify_all();
        }
    }

    fn add_worker(&self) {
        self.active_workers.fetch_add(1, Ordering::Relaxed);
    }

    fn worker_finished(&self) {
        if self.active_workers.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.close_all();
        }
    }

    fn register_waiter(&self, chunk: usize) {
        self.waiting_chunk.store(chunk, Ordering::Relaxed);
        // Pair with assignment/closure fences before rechecking the owner.
        fence(Ordering::SeqCst);
        #[cfg(test)]
        if let Some(observer) = self.wait_observer.get() {
            observer.send(chunk).unwrap();
        }
    }

    #[inline]
    fn wait<'a>(&self, guard: std::sync::MutexGuard<'a, ()>) -> std::sync::MutexGuard<'a, ()> {
        #[cfg(not(test))]
        {
            self.wait_cv.wait(guard).unwrap_or_else(PoisonError::into_inner)
        }
        #[cfg(test)]
        {
            let (next, timeout) = self
                .wait_cv
                .wait_timeout(guard, std::time::Duration::from_secs(10))
                .unwrap_or_else(PoisonError::into_inner);
            assert!(!timeout.timed_out(), "owner publication was not woken");
            next
        }
    }

    #[inline]
    fn wait_owner(&self, chunk: usize) -> Option<usize> {
        let owner = self.slots[chunk].load(Ordering::Acquire);
        if owner != UNASSIGNED_OWNER {
            return Some(owner);
        }
        self.wait_owner_slow(chunk)
    }

    #[cold]
    #[inline(never)]
    fn wait_owner_slow(&self, chunk: usize) -> Option<usize> {
        let mut guard = self.wait_lock.lock().unwrap_or_else(PoisonError::into_inner);
        #[cfg(test)]
        self.wait_locks.fetch_add(1, Ordering::Relaxed);
        // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
        self.register_waiter(chunk);
        #[cfg(test)]
        let mut checks = 0;
        loop {
            #[cfg(test)]
            {
                checks += 1;
                assert!(checks <= 10_000, "owner wait repeated without blocking");
            }
            // #[gamma::skip(expr.increment, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
            let owner = self.slots[chunk].load(Ordering::Acquire);
            // #[gamma::skip(cond.always_false, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
            if owner != UNASSIGNED_OWNER {
                self.waiting_chunk.store(usize::MAX, Ordering::Relaxed);
                return Some(owner);
            }
            // #[gamma::skip(cond.always_false, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
            if self.closed.load(Ordering::Acquire) {
                self.waiting_chunk.store(usize::MAX, Ordering::Relaxed);
                return None;
            }
            guard = self.wait(guard);
        }
    }
}

struct WorkerFinishGuard<'a>(&'a ChunkOwners);

#[cfg(test)]
#[path = "parallel_mutation_tests.rs"]
mod mutation_tests;

impl Drop for WorkerFinishGuard<'_> {
    fn drop(&mut self) {
        self.0.worker_finished();
    }
}

struct OrderedWork<'a> {
    cursor: &'a AtomicUsize,
    owners: &'a ChunkOwners,
    worker: usize,
}

impl OrderedWork<'_> {
    // #[gamma::skip(fn_value.none, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
    fn claim(&self, splits: &Splits<'_>) -> Option<(Boundary, Option<usize>)> {
        // #[gamma::skip(literal.int_decrement, literal.int_increment, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
        let index = self.cursor.fetch_add(1, Ordering::Relaxed);
        let chunk = splits.chunk(index)?;
        // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
        self.owners.assign(index, self.worker);
        Some(chunk)
    }
}

fn requested_chunks(threads: WorkerCount) -> usize {
    threads.get().saturating_mul(CHUNKS_PER_THREAD)
}

/// Wait for a worker and resume any panic with its original payload.
///
/// [`ScopedJoinHandle::join`] returns the panic payload instead of raising it.
/// Leaving a scope to join a panicked worker raises a different panic, so a
/// caller catching the unwind misses the original worker payload.
pub(crate) fn join_worker<T>(worker: ScopedJoinHandle<'_, T>) -> T {
    worker.join().unwrap_or_else(|payload| panic::resume_unwind(payload))
}

/// Start `body` on a thread of `scope` and return any OS thread-creation error
/// instead of panicking like [`thread::Scope::spawn`].
pub(crate) fn spawn_worker<'scope, T, B>(scope: &'scope thread::Scope<'scope, '_>, body: B) -> Result<ScopedJoinHandle<'scope, T>, Error>
where
    B: FnOnce() -> T + Send + 'scope,
    T: Send + 'scope,
{
    #[cfg(test)]
    let body = {
        let faults = (
            INJECT_WORKER_BUILD_FAILURE.get(),
            INJECT_WORKER_PANIC.get(),
            INJECT_SPAWN_PANIC.replace(false),
            INJECT_ASSEMBLY_PANIC.get(),
        );
        move || {
            INJECT_WORKER_BUILD_FAILURE.set(faults.0);
            INJECT_WORKER_PANIC.set(faults.1);
            INJECT_ASSEMBLY_PANIC.set(faults.3);
            if faults.2 {
                panic::panic_any(InjectedPanic);
            }
            body()
        }
    };
    let spawn = || thread::Builder::new().spawn_scoped(scope, body);
    #[cfg(test)]
    let spawn = || {
        if injected_spawn_refusal() {
            Err(io::Error::from(io::ErrorKind::WouldBlock))
        } else {
            spawn()
        }
    };
    let worker = spawn()?;
    #[cfg(test)]
    SPAWNED_THREADS.set(SPAWNED_THREADS.get() + 1);
    Ok(worker)
}

// Test-only refusal of a thread spawn, which only an exhausted system causes.
// Threads are started from the calling thread, so a thread-local reaches them.
#[cfg(test)]
std::thread_local! {
    /// How many spawns succeed before the next is refused, or `None` for all.
    pub(crate) static SPAWNS_BEFORE_REFUSAL: core::cell::Cell<Option<usize>> =
        const { core::cell::Cell::new(None) };
}

#[cfg(test)]
fn injected_spawn_refusal() -> bool {
    SPAWNS_BEFORE_REFUSAL.with(|remaining| match remaining.get() {
        None => false,
        Some(0) => {
            remaining.set(None);
            true
        }
        Some(count) => {
            remaining.set(Some(count - 1));
            false
        }
    })
}

fn worker_channel() -> WorkerChannel {
    let (sender, receiver) = spsc_channel(QUEUE_DEPTH);
    // One deeper than the forward queue, so returning a batch never blocks the
    // consumer even with every forward slot in flight.
    let (returns, recycled) = spsc_channel(QUEUE_DEPTH.saturating_add(1));
    WorkerChannel {
        sender,
        receiver,
        returns,
        recycled,
    }
}

/// Multi-threaded parser for an input already held in memory.
///
/// See the [module documentation](self) for when threads help, how splitting
/// works, which formats can split, and an example.
#[derive(Clone, Debug)]
pub struct ParallelParser<F = Dynamic> {
    format: FormatOptions,
    options: ParseOptions,
    threads: NonZeroUsize,
    batch_records: NonZeroUsize,
    threshold: usize,
    marker: PhantomData<fn() -> F>,
}

/// Configuration builder for a [`ParallelParser`].
#[derive(Clone, Debug)]
pub struct ParallelParserBuilder<F = Dynamic> {
    format: FormatOptions,
    options: ParseOptions,
    threads: usize,
    batch_records: usize,
    threshold: usize,
    marker: PhantomData<fn() -> F>,
}

impl ParallelParser<Dynamic> {
    /// Configure a parser with an explicit format and parse configuration.
    ///
    /// ```
    /// # #[cfg(feature = "parallel")] {
    /// use coseva::config::{FormatOptions, ParseOptions};
    /// use coseva::parallel::ParallelParser;
    ///
    /// let parser = ParallelParser::builder_with_options(FormatOptions::TSV, ParseOptions::new())
    ///     .build()
    ///     .expect("valid parallel configuration");
    /// let records = parser.byte_records(b"city\tpop\nBoston\t650706\n")?;
    /// assert_eq!(records.len(), 1);
    /// # }
    /// # Ok::<(), coseva::Error>(())
    /// ```
    #[must_use]
    pub fn builder_with_options(format: FormatOptions, options: ParseOptions) -> ParallelParserBuilder {
        ParallelParserBuilder::new(format, options)
    }
}

impl<F: StaticFormat> ParallelParser<F> {
    /// Configure parsing with the format named by `F`.
    ///
    /// Each worker kernel specializes for `F` just like [`SliceReader<F>`], so
    /// threads and static formats compose.
    #[must_use]
    pub fn builder(options: ParseOptions) -> ParallelParserBuilder<F> {
        ParallelParserBuilder::new(crate::format::validated::<F>(), options)
    }
}

fn available_threads(available: io::Result<NonZeroUsize>) -> usize {
    available.map_or(1, NonZeroUsize::get)
}

impl<F: CsvFormat> ParallelParserBuilder<F> {
    fn new(format: FormatOptions, options: ParseOptions) -> Self {
        Self {
            format,
            options,
            threads: available_threads(thread::available_parallelism()),
            batch_records: DEFAULT_BATCH_RECORDS,
            threshold: DEFAULT_PARALLEL_THRESHOLD_BYTES,
            marker: PhantomData,
        }
    }

    /// Inspect the configuration and construct the parser.
    ///
    /// # Errors
    ///
    /// Rejects zero thread or batch counts, invalid parse configuration, and
    /// formats that cannot split into independent records.
    pub fn build(self) -> Result<ParallelParser<F>, Error> {
        let threads = NonZeroUsize::new(self.threads)
            .ok_or_else(|| Error::detailed(ErrorKind::Configuration, "parallel thread count must be nonzero"))?;
        let batch_records = NonZeroUsize::new(self.batch_records)
            .ok_or_else(|| Error::detailed(ErrorKind::Configuration, "parallel batch size must be nonzero"))?;
        let parser = ParallelParser {
            format: self.format,
            options: self.options,
            threads,
            batch_records,
            threshold: self.threshold,
            marker: PhantomData,
        };
        parser.check_splittable()?;
        parser.options.clone().into_settings(parser.format)?;
        Ok(parser)
    }

    /// Set the maximum number of worker threads. `build` rejects zero.
    ///
    /// Defaults to [`thread::available_parallelism`], or one when unavailable.
    /// Workers beyond the number of input chunks do not start.
    #[must_use]
    pub const fn threads(mut self, threads: usize) -> Self {
        self.threads = threads;
        self
    }

    /// Set the number of records per worker batch. `build` rejects zero.
    ///
    /// Defaults to 8192. Memory use is bounded by worker count times batch size
    /// times a small queue depth.
    #[must_use]
    pub const fn batch_records(mut self, records: usize) -> Self {
        self.batch_records = records;
        self
    }

    /// Set the byte threshold below which parsing stays on the calling thread.
    ///
    /// Defaults to 32 MiB. Zero enables threading for any input size.
    #[must_use]
    pub const fn parallel_threshold(mut self, bytes: usize) -> Self {
        self.threshold = bytes;
        self
    }
}

impl<F: CsvFormat> ParallelParser<F> {
    // Measured with `for_each_batch` on owned records against a serial owned
    // `SliceReader` parse, minimum of 40 runs, in two runs at load average 5.8
    // to 7.9 on 16 CPUs; medians on this shared host vary by 10 to 20 percent.
    // At 8, 16, 32 and 64 MiB, two threads ran at 0.68, 0.95, 0.80 to 0.81 and
    // 0.66 to 0.67 times serial speed, and four threads at 0.92 to 1.07, 1.14
    // to 1.28, 1.36 to 1.45 and 0.75 to 0.76. Both lose to a serial parse at
    // some sizes, but the fallback chosen here also batches fresh records and
    // ran at 0.65 to 0.70 times serial at every size. Two threads come within
    // 5 percent of it at 64 MiB and beat it below that, and four beat it at
    // every size, so no minimum thread count routes to it.
    fn uses_serial_fallback(&self, input: &[u8], start: Boundary, threads: WorkerCount) -> bool {
        threads.is_single() || input.len().saturating_sub(start.byte).lt(&self.threshold)
    }

    /// Return the headers that this parser uses for `input`.
    ///
    /// # Errors
    ///
    /// Returns an error for an invalid format or a parse error in the header
    /// record.
    pub fn headers(&self, input: &(impl AsRef<[u8]> + ?Sized)) -> Result<Option<ByteRecord>, Error> {
        let input = input.as_ref();
        let mut probe = SliceReader::<F>::build(input, self.format, self.options.clone())?;
        Ok(probe.headers()?.cloned())
    }

    /// Parse `input` and pass each batch of records to `consume`.
    ///
    /// `consume` runs on the calling thread and receives batches in document
    /// order. It receives each batch by mutable reference so it can drain or
    /// take records without copying them. Any records left in the batch are
    /// dropped.
    ///
    /// `consume` reports failure in its own error type, which stops parsing and
    /// returns unchanged. You can also use that error type to stop early. The
    /// [`From`] bound requires `E` to carry a parse failure. If your consumer
    /// cannot fail, use [`Error`].
    ///
    /// ```
    /// # #[cfg(feature = "parallel")] {
    /// use coseva::ByteRecord;
    /// use coseva::config::{Headers, ParseOptions};
    /// use coseva::format::Csv;
    /// use coseva::parallel::ParallelParser;
    ///
    /// let document = "1,10\n2,20\n3,30\n";
    /// let parser = ParallelParser::<Csv>::builder(ParseOptions::new().headers(Headers::None))
    ///     .build()
    ///     .expect("valid parallel configuration");
    ///
    /// // Move each batch's records out instead of copying them.
    /// let mut records: Vec<ByteRecord> = Vec::new();
    /// parser.for_each_batch::<_, coseva::Error>(document.as_bytes(), |batch| {
    ///     records.append(batch);
    ///     Ok(())
    /// })?;
    /// assert_eq!(records.len(), 3);
    /// assert_eq!(records[2].get(1), Some(b"30".as_slice()));
    ///
    /// // An error of the consumer's own type stops parsing and comes back unchanged.
    /// #[derive(Debug)]
    /// enum Stop {
    ///     Found,
    ///     Csv(coseva::Error),
    /// }
    /// impl From<coseva::Error> for Stop {
    ///     fn from(error: coseva::Error) -> Self {
    ///         Self::Csv(error)
    ///     }
    /// }
    /// let result = parser.for_each_batch(document.as_bytes(), |batch| {
    ///     match batch
    ///         .iter()
    ///         .any(|record| record.get(0) == Some(b"2".as_slice()))
    ///     {
    ///         true => Err(Stop::Found),
    ///         false => Ok(()),
    ///     }
    /// });
    /// assert!(matches!(result, Err(Stop::Found)));
    /// # }
    /// # Ok::<(), coseva::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns a configuration error if the format cannot split cleanly, the
    /// parse error at the lowest byte offset, or any error from `consume`.
    /// Returns an [`ErrorKind::Io`] error if the system refuses to start a
    /// thread.
    pub fn for_each_batch<C, E>(&self, input: &(impl AsRef<[u8]> + ?Sized), mut consume: C) -> Result<(), E>
    where
        C: FnMut(&mut Vec<ByteRecord>) -> Result<(), E>,
        E: From<Error>,
    {
        let input = input.as_ref();
        let (options, start) = self.prepare(input)?;

        let threads = WorkerCount::requested(self.threads);
        if self.uses_serial_fallback(input, start, threads) {
            // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "prepare already built this input with the same validated format, buffer capacity and BOM policy; resolving headers and field count introduces no new build errors.")]
            let mut parser = SliceReader::<F>::build(input, self.format, options)?;
            let mut pool = Vec::new();
            // The consumer's error cannot travel through a chunk's own result
            // type, so it is set aside here and raised once the chunk stops.
            let mut refused = None;
            let _ = self.parse_chunk(
                &mut parser,
                start,
                ChunkEnd::Document(input),
                &mut pool,
                &mut Batch::default(),
                |mut batch, _chunk_done| match consume(&mut batch.0) {
                    Ok(()) => Ok(BatchDisposition::Reuse(batch)),
                    Err(error) => {
                        refused = Some(error);
                        Ok(BatchDisposition::Stop)
                    }
                },
            )?;
            return refused.map_or(Ok(()), Err);
        }

        let splits = Splits::new(input, self.format.dialect, start, requested_chunks(threads));
        #[cfg(test)]
        SPLIT_STORAGE.set(Some(splits.most_chunks()));
        let cursor = AtomicUsize::new(
            // #[gamma::skip(literal.int_increment, reason = "interrupted campaign: timeout or out of memory")]
            0,
        );
        let worker_range = splits.first_chunks(threads.get());
        let owners = ChunkOwners::new(splits.most_chunks(), 1);
        thread::scope(|scope| {
            let _abandon_on_unwind = AbandonOnUnwind(&splits);
            let scanner = spawn_worker(scope, || splits.scan())?;
            let mut workers = Vec::new();
            let mut receivers = Vec::new();
            let mut returns = Vec::new();
            let mut refused = None;
            for worker in worker_range {
                let channel = worker_channel();
                receivers.push(channel.receiver);
                returns.push(channel.returns);
                let (splits, options, this, owners) = (&splits, options.clone(), &self, &owners);
                let work = OrderedWork {
                    cursor: &cursor,
                    owners,
                    worker,
                };
                owners.add_worker();
                let spawned = spawn_worker(scope, move || {
                    let _finish = WorkerFinishGuard(owners);
                    // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
                    this.run_worker(input, options, splits, &work, &channel.sender, &channel.recycled);
                    drop(channel.sender);
                    // Drain returned batches until `for_each_batch` drops
                    // `returns` after `drain` completes so each worker frees
                    // its own allocations in its own arena.
                    // #[gamma::skip(cond.negate, result.is_ok_to_is_err, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
                    while channel.recycled.recv().is_ok() {}
                });
                match spawned {
                    Ok(handle) => workers.push(handle),
                    Err(error) => {
                        owners.worker_finished();
                        refused = Some(error);
                        break;
                    }
                }
            }
            owners.worker_finished();

            // Draining drops the receivers, so a worker still sending finds its
            // consumer gone, and abandoning the splits releases a worker still
            // waiting for a chunk, so every one stops before it is joined.
            let drained = match refused {
                None => drain(receivers, &returns, &owners, &splits, &mut consume),
                Some(error) => {
                    drop(receivers);
                    Err(E::from(error))
                }
            };
            drop(returns);
            splits.abandon();
            join_worker(scanner);
            workers.into_iter().for_each(join_worker);
            #[cfg(test)]
            ORDERED_FINAL_STATE.set(Some((
                owners.active_workers.load(Ordering::Relaxed),
                owners.closed.load(Ordering::Relaxed),
                splits.chunk(0).is_none(),
            )));
            drained
        })
    }

    /// Parse `input` and pass each borrowed record to `consume` on a worker.
    ///
    /// Use this fast path when you do not need document order or owned records.
    /// Unlike [`Self::for_each_batch`], `consume` runs on worker threads and
    /// receives a borrowed [`Record`]. Nothing is copied into an owned record
    /// and nothing crosses a channel. Before choosing this path for throughput,
    /// benchmark your actual consumer.
    ///
    /// Because `consume` runs on several threads at once, it must be [`Sync`],
    /// and it must synchronize any state it touches. Records arrive in no
    /// guaranteed order. `consume` reports failure in its own error type, which
    /// stops parsing and returns unchanged, so it also lets you stop early. The
    /// [`From`] bound lets `E` carry a parse failure, and [`Send`] lets a
    /// worker return it. If your consumer cannot fail, use [`Error`].
    ///
    /// Below the [threshold](ParallelParserBuilder::parallel_threshold), or
    /// with one thread, the calling thread parses the records in document
    /// order. That fallback needs no `Sync` and produces the same result.
    ///
    /// # Ordering and errors
    ///
    /// The reported failure is deterministic despite unordered execution.
    /// Chunks starting before the earliest failure remain eligible so an
    /// earlier error cannot be hidden. Workers abandon any chunk at or after
    /// that offset.
    ///
    /// Side effects are not deterministic. Another worker can already run
    /// `consume` for records after the reported failure. After a framing error
    /// such as a stray quote, those calls can even receive fragments of a
    /// quoted field that serial parsing never yields. Each worker inspects the
    /// failure fence before each call, which stops only calls that did not
    /// start yet. If side effects must stop at the exact failure, use
    /// [`Self::for_each_batch`] instead.
    ///
    /// # Panics
    ///
    /// If `consume` panics, the calling thread resumes the panic with its
    /// original payload after every worker stops. The panicking worker fences
    /// off the whole document as it unwinds. Other workers start no new calls
    /// after that, while calls already in progress finish.
    ///
    /// ```
    /// # #[cfg(feature = "parallel")] {
    /// use std::sync::atomic::{AtomicU64, Ordering};
    ///
    /// use coseva::config::{Headers, ParseOptions};
    /// use coseva::format::Csv;
    /// use coseva::parallel::ParallelParser;
    ///
    /// let document = "1,10\n2,20\n3,30\n";
    /// let parser = ParallelParser::<Csv>::builder(ParseOptions::new().headers(Headers::None))
    ///     .build()
    ///     .expect("valid parallel configuration");
    ///
    /// let total = AtomicU64::new(0);
    /// parser.for_each_record::<_, coseva::Error>(document.as_bytes(), |record| {
    ///     total.fetch_add(record.parse::<u64>(1)?.unwrap_or(0), Ordering::Relaxed);
    ///     Ok(())
    /// })?;
    /// assert_eq!(total.into_inner(), 60);
    /// # }
    /// # Ok::<(), coseva::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns a configuration error if the format cannot split cleanly, the
    /// parse error at the lowest byte offset, or any error from `consume`.
    /// Returns an [`ErrorKind::Io`] error if the system refuses to start a
    /// thread.
    pub fn for_each_record<C, E>(&self, input: &(impl AsRef<[u8]> + ?Sized), consume: C) -> Result<(), E>
    where
        C: Fn(&Record<'_>) -> Result<(), E> + Sync,
        E: From<Error> + Send,
    {
        let input = input.as_ref();
        let (options, start) = self.prepare(input)?;

        let threads = WorkerCount::requested(self.threads);
        if self.uses_serial_fallback(input, start, threads) {
            // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "prepare already built this input with the same validated format, buffer capacity and BOM policy; resolving headers and field count introduces no new build errors.")]
            let mut parser = SliceReader::<F>::build(input, self.format, options)?;
            // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "prepare supplies an in-input boundary with field zero and already resolved headers and field count, so seek has no remaining fallible discovery.")]
            parser.seek(start.into())?;
            #[expect(
                unused_parens,
                reason = "isolate the infallible advance mutation from fallible record parsing and the callback"
            )]
            while let Some(mut line) = (
                // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "Headers are resolved and every previous line was fully settled successfully; advance cannot fail from deferred parsing or a latched failure on this path.")]
                parser.next_line()?
            ) {
                consume(&line.record()?)?;
            }
            return Ok(());
        }

        let splits = Splits::new(input, self.format.dialect, start, requested_chunks(threads));
        #[cfg(test)]
        SPLIT_STORAGE.set(Some(splits.most_chunks()));
        unordered::for_each::<F, _, _>(input, self.format, &options, &splits, threads, &consume)
    }

    /// Fold the records into one accumulator per worker.
    ///
    /// Use this method to reduce a document in parallel, such as a sum, a
    /// count, or a histogram. Reducing into shared state with
    /// [`Self::for_each_record`] makes workers contend on one cache line, which
    /// is slower than serial parsing. Here, each worker creates its own
    /// accumulator with `init`, folds each [`Record`] into it with `fold`, and
    /// returns it. The hot loop uses no shared accumulator. Scaling depends on
    /// the consumer and workload, as measured by the `parallel_scaling`
    /// benchmark group.
    ///
    /// The returned vector holds one accumulator per worker in no guaranteed
    /// order. A worker that claims no chunk still returns its initial seed.
    /// Combine the returned accumulators as your reduction needs, such as
    /// summing numbers or merging maps. Both `init` and `fold` run on worker
    /// threads, so both must be [`Sync`], and the accumulator must be [`Send`].
    ///
    /// Below the [threshold](ParallelParserBuilder::parallel_threshold), or
    /// with one thread, the calling thread folds all records into one
    /// accumulator. The result is a one-element vector with the same reduction
    /// value.
    ///
    /// # Ordering and errors
    ///
    /// Like [`Self::for_each_record`], records reach `fold` in no guaranteed
    /// order, and the reported failure is at the lowest byte offset in the
    /// document. Another worker can already run `fold` for records after that
    /// failure because the fence stops only calls that did not start yet. Any
    /// error returned by `fold` comes back unchanged, so it also lets you stop
    /// early.
    ///
    /// # Panics
    ///
    /// Like [`Self::for_each_record`], a panic in `init` or `fold` resumes on
    /// the calling thread with its original payload. No new `fold` call starts
    /// after the panicking worker unwinds.
    ///
    /// ```
    /// # #[cfg(feature = "parallel")] {
    /// use coseva::config::{Headers, ParseOptions};
    /// use coseva::format::Csv;
    /// use coseva::parallel::ParallelParser;
    ///
    /// let document = "1,10\n2,20\n3,30\n";
    /// let parser = ParallelParser::<Csv>::builder(ParseOptions::new().headers(Headers::None))
    ///     .build()
    ///     .expect("valid parallel configuration");
    ///
    /// let subtotals = parser.fold::<u64, _, _, coseva::Error>(
    ///     document.as_bytes(),
    ///     || 0,
    ///     |sum, record| {
    ///         *sum += record.parse::<u64>(1)?.unwrap_or(0);
    ///         Ok(())
    ///     },
    /// )?;
    /// assert_eq!(subtotals.into_iter().sum::<u64>(), 60);
    /// # }
    /// # Ok::<(), coseva::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns a configuration error if the format cannot split cleanly, the
    /// parse error at the lowest byte offset, or any error from `fold`. Returns
    /// an [`ErrorKind::Io`] error if the system refuses to start a thread.
    pub fn fold<T, Init, Fold, E>(&self, input: &(impl AsRef<[u8]> + ?Sized), init: Init, fold: Fold) -> Result<Vec<T>, E>
    where
        Init: Fn() -> T + Sync,
        Fold: Fn(&mut T, &Record<'_>) -> Result<(), E> + Sync,
        T: Send,
        E: From<Error> + Send,
    {
        let input = input.as_ref();
        let (options, start) = self.prepare(input)?;

        let threads = WorkerCount::requested(self.threads);
        if self.uses_serial_fallback(input, start, threads) {
            // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "prepare already built this input with the same validated format, buffer capacity and BOM policy; resolving headers and field count introduces no new build errors.")]
            let mut parser = SliceReader::<F>::build(input, self.format, options)?;
            // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "prepare supplies an in-input boundary with field zero and already resolved headers and field count, so seek has no remaining fallible discovery.")]
            parser.seek(start.into())?;
            let mut accumulator = init();
            #[expect(
                unused_parens,
                reason = "isolate the infallible advance mutation from fallible record parsing and the callback"
            )]
            while let Some(mut line) = (
                // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "Headers are resolved and every previous line was fully settled successfully; advance cannot fail from deferred parsing or a latched failure on this path.")]
                parser.next_line()?
            ) {
                fold(&mut accumulator, &line.record()?)?;
            }
            return Ok(vec![accumulator]);
        }

        let splits = Splits::new(input, self.format.dialect, start, requested_chunks(threads));
        #[cfg(test)]
        SPLIT_STORAGE.set(Some(splits.most_chunks()));
        unordered::drive::<F, T, _, _, _>(input, self.format, &options, &splits, threads, &init, &fold)
    }

    /// Parse `input` and collect every record.
    ///
    /// This method holds all records from the document in memory at once.
    /// [`Self::for_each_batch`] avoids holding the full collection, so use this
    /// method only when you need all records in memory.
    ///
    /// # Errors
    ///
    /// Same as [`Self::for_each_batch`].
    #[expect(
        clippy::missing_panics_doc,
        reason = "successfully collected records consume input, so the capacity estimate cannot divide by zero"
    )]
    pub fn byte_records(&self, input: &(impl AsRef<[u8]> + ?Sized)) -> Result<Vec<ByteRecord>, Error> {
        let input = input.as_ref();
        let (options, start) = self.prepare(input)?;

        let threads = WorkerCount::requested(self.threads);
        if self.uses_serial_fallback(input, start, threads) {
            // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "prepare already built this input with the same validated format, buffer capacity and BOM policy; resolving headers and field count introduces no new build errors.")]
            let mut parser = SliceReader::<F>::build(input, self.format, options)?;
            // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "prepare supplies an in-input boundary with field zero and already resolved headers and field count, so seek has no remaining fallible discovery.")]
            parser.seek(start.into())?;
            let remaining = input.len().saturating_sub(start.byte);
            let mut records = Vec::new();
            loop {
                let mut record = ByteRecord::new();
                if
                // #[gamma::skip(cond.always_false, reason = "interrupted campaign: timeout or out of memory")]
                !parser.read_next_byte_record_into(&mut record)? {
                    // #[gamma::skip(loop.break_to_continue, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
                    // #[gamma::skip(loop.delete_break, tag = "outofmem", reason = "written by cargo gamma suppress 2026-12-11")]
                    break;
                }
                #[cfg(test)]
                assert!(
                    !record.byte_range().is_empty(),
                    "a successfully collected record must consume input"
                );
                records.push(record);
                if records.len() == 64 {
                    let observed = records[63].byte_range().end.saturating_sub(start.byte);
                    let estimate = remaining
                        .saturating_mul(64)
                        .checked_div(observed)
                        .expect("successfully collected records consume input after the start boundary");
                    let estimate = estimate.saturating_add(estimate >> 4).min(remaining);
                    records.reserve(estimate.saturating_sub(records.len()));
                }
            }
            return Ok(records);
        }

        self.byte_records_parallel(input, &options, start, threads)
    }

    fn byte_records_parallel(
        &self,
        input: &[u8],
        options: &ParseOptions,
        start: Boundary,
        threads: WorkerCount,
    ) -> Result<Vec<ByteRecord>, Error> {
        let splits = Splits::new(input, self.format.dialect, start, requested_chunks(threads));
        #[cfg(test)]
        SPLIT_STORAGE.set(Some(splits.most_chunks()));
        let max_chunks = splits.most_chunks();
        let cursor = AtomicUsize::new(0);
        let earliest_error = AtomicUsize::new(
            // #[gamma::skip(expr.decrement, tag = "equivalent", reason = "Chunk indices are bounded by the input slice length (at most isize::MAX), so neither usize::MAX nor usize::MAX-1 fences any valid chunk.")]
            usize::MAX,
        );
        let chunk_lens: Box<[AtomicUsize]> = (0..max_chunks)
            .map(|_| {
                AtomicUsize::new(
                    // #[gamma::skip(expr.decrement, reason = "interrupted campaign: timeout or out of memory")]
                    usize::MAX,
                )
            })
            .collect();
        #[cfg(test)]
        COLLECT_STORAGE.set(Some(chunk_lens.len()));
        let first_error: Mutex<Option<(usize, Error)>> = Mutex::new(None);
        let coordinator = CollectCoordinator::new();
        let worker_range = splits.first_chunks(threads.get());

        let builder = thread::scope(|scope| {
            let _abandon_on_unwind = AbandonOnUnwind(&splits);
            let scanner = spawn_worker(scope, || splits.scan())?;
            let mut workers = Vec::new();
            let mut refused = None;

            for _ in worker_range {
                let (splits, options, this) = (&splits, options.clone(), &self);
                let (cursor, earliest_error, chunk_lens, first_error, coordinator) =
                    (&cursor, &earliest_error, &chunk_lens, &first_error, &coordinator);
                let spawned = spawn_worker(scope, move || {
                    let mut guard = CollectPhaseGuard::new(coordinator);
                    let owned_chunks = this.run_collect_worker(input, options, splits, cursor, earliest_error, chunk_lens, first_error);
                    let action = guard.finish_phase1();
                    if let CollectPhase2::Assemble(builder) = action {
                        #[cfg(test)]
                        if INJECT_ASSEMBLY_PANIC.get() {
                            panic::panic_any(InjectedPanic);
                        }
                        for (chunk_index, records) in owned_chunks {
                            builder.write_chunk(chunk_index, records);
                        }
                    }
                });
                match spawned {
                    Ok(handle) => workers.push(handle),
                    Err(error) => {
                        refused = Some(error);
                        break;
                    }
                }
            }

            let abort_all = |scanner, workers: Vec<_>| {
                abort_collect_scan(&coordinator, &splits);
                join_worker(scanner);
                workers.into_iter().for_each(join_worker);
            };
            if let Some(error) = refused {
                abort_all(scanner, workers);
                return Err(error);
            }
            if coordinator.wait_phase1(workers.len()) {
                abort_all(scanner, workers);
                unreachable!("panicked worker must re-raise on join");
            }
            let error = first_error.lock().unwrap_or_else(PoisonError::into_inner).take();
            if let Some((_, error)) = error {
                // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
                abort_all(scanner, workers);
                return Err(error);
            }

            let mut lens = Vec::with_capacity(max_chunks);
            for slot in &chunk_lens {
                let len = slot.load(Ordering::Acquire);
                #[cfg(test)]
                COLLECT_LENGTH_READS.set(COLLECT_LENGTH_READS.get() + 1);
                // #[gamma::skip(cond.always_false, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
                if len == usize::MAX {
                    // #[gamma::skip(loop.delete_break, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
                    break;
                }
                lens.push(len);
            }
            let builder = Arc::new(DisjointVecBuilder::from_chunk_lens(&lens));
            // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
            coordinator.begin_phase2(Arc::clone(&builder));

            join_worker(scanner);
            workers.into_iter().for_each(join_worker);
            Ok(builder)
        })?;
        drop(coordinator);
        Ok(Arc::try_unwrap(builder)
            .expect("every worker dropped its builder handle before join")
            .into_vec())
    }

    #[expect(clippy::too_many_arguments, reason = "internal worker driver sharing scoped references")]
    fn run_collect_worker(
        &self,
        input: &[u8],
        options: ParseOptions,
        splits: &Splits<'_>,
        cursor: &AtomicUsize,
        earliest_error: &AtomicUsize,
        chunk_lens: &[AtomicUsize],
        first_error: &Mutex<Option<(usize, Error)>>,
    ) -> Vec<(usize, Vec<ByteRecord>)> {
        self.run_collect_worker_checked(input, options, splits, cursor, earliest_error, chunk_lens, first_error, |_| {})
    }

    #[expect(clippy::too_many_arguments, reason = "private scheduling seam retains the scoped worker state")]
    fn run_collect_worker_checked(
        &self,
        input: &[u8],
        options: ParseOptions,
        splits: &Splits<'_>,
        cursor: &AtomicUsize,
        earliest_error: &AtomicUsize,
        chunk_lens: &[AtomicUsize],
        first_error: &Mutex<Option<(usize, Error)>>,
        mut checkpoint: impl FnMut(usize),
    ) -> Vec<(usize, Vec<ByteRecord>)> {
        let mut owned = Vec::new();
        let first_idx = cursor.fetch_add(1, Ordering::Relaxed);
        // #[gamma::skip(relational.ge_to_gt, tag = "equivalent", reason = "The cursor uniquely assigns each chunk; an error recorded by another worker cannot have this newly claimed index.")]
        if first_idx >= earliest_error.load(Ordering::Acquire) {
            // #[gamma::skip(return_value.default, tag = "equivalent", reason = "No chunk has been parsed or pushed, so owned is still the unallocated empty Vec.")]
            return owned;
        }
        let Some(first_chunk) = splits.chunk(first_idx) else {
            // #[gamma::skip(return_value.default, tag = "equivalent", reason = "No chunk has been parsed or pushed, so owned is still the unallocated empty Vec.")]
            return owned;
        };

        let parser = SliceReader::<F>::build(input, self.format, options);
        #[cfg(test)]
        let parser = injected_build_failure().map_or(parser, Err);
        let mut parser = match parser {
            Ok(parser) => parser,
            Err(error) => {
                record_collect_error(first_idx, error, earliest_error, first_error);
                // #[gamma::skip(return_value.default, tag = "equivalent", reason = "Parser construction failed before any chunk could be parsed or pushed into owned.")]
                return owned;
            }
        };

        #[cfg(test)]
        injected_panic();

        checkpoint(first_idx);
        let mut next = Some((first_idx, first_chunk));
        #[cfg(test)]
        let mut remaining_chunks = splits.most_chunks();
        while let Some((chunk_index, (start, end))) = next {
            #[cfg(test)]
            {
                assert!(remaining_chunks != 0, "a collector must advance or stop after each claimed chunk");
                remaining_chunks -= 1;
            }
            // #[gamma::skip(relational.ge_to_gt, tag = "equivalent", reason = "This uniquely claimed chunk has not been parsed yet; only a different chunk can have recorded an error.")]
            if chunk_index >= earliest_error.load(Ordering::Acquire) {
                break;
            }
            let end = end.map_or(ChunkEnd::Document(input), ChunkEnd::Boundary);
            match parse_collect_chunk(&mut parser, start, end) {
                Ok(records) => {
                    chunk_lens[chunk_index].store(records.len(), Ordering::Release);
                    owned.push((chunk_index, records));
                }
                Err(error) => {
                    record_collect_error(chunk_index, error, earliest_error, first_error);
                    return owned;
                }
            }
            let idx = cursor.fetch_add(
                // #[gamma::skip(literal.int_decrement, reason = "interrupted campaign: timeout or out of memory")]
                1,
                Ordering::Relaxed,
            );
            checkpoint(idx);
            // #[gamma::skip(relational.ge_to_gt, tag = "equivalent", reason = "The cursor uniquely assigns each chunk; an error recorded before parsing this newly claimed index must belong to a different index.")]
            if idx >= earliest_error.load(Ordering::Acquire) {
                // #[gamma::skip(loop.break_to_continue, reason = "interrupted campaign: timeout or out of memory")]
                break;
            }
            // #[gamma::skip(stmt.delete_assign, reason = "interrupted campaign: timeout or out of memory")]
            next = splits.chunk(idx).map(|chunk| (idx, chunk));
        }
        owned
    }

    /// Reject a format whose records cannot be located without parsing it.
    fn check_splittable(&self) -> Result<(), Error> {
        let format = &self.format;
        let unsupported = if format.dialect.comment.is_some() {
            "parallel parsing cannot split a format with comments"
        } else if format.dialect.escape != Escape::DoubleQuote {
            "parallel parsing cannot split a format escaping with anything but doubled quotes"
        } else if format.dialect.multibyte() {
            "parallel parsing cannot split a format with multi-byte separators"
        } else if !format.syntax.quoting_enabled() {
            "parallel parsing cannot split a format with quoting disabled"
        } else if format.syntax.permits_unquoted_quotes() {
            "parallel parsing cannot split a format permitting bare quotes in unquoted fields"
        } else if format.blank_records == BlankRecords::Skip {
            "parallel parsing cannot split a format that skips blank records"
        } else {
            return Ok(());
        };

        Err(Error::detailed(ErrorKind::Configuration, unsupported))
    }

    /// Resolve headers and field width serially, and locate the first record.
    ///
    /// Both steps must run once for the whole document rather than once per
    /// chunk. Otherwise a later chunk treats a data record as headers. Also,
    /// [`FieldCount::MatchFirst`] must match against the first record of the
    /// document rather than each chunk.
    fn prepare(&self, input: &[u8]) -> Result<(ParseOptions, Boundary), Error> {
        let mut probe = SliceReader::<F>::build(input, self.format, self.options.clone())?;
        let headers = probe.headers()?.cloned();
        let start = Boundary::from(probe.location());

        let field_count = if self.options.requested_field_count() == FieldCount::MatchFirst {
            // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "The probe has resolved its headers and has no unsettled data record or latched failure; parsing the first positioned line happens in line.record below.")]
            let first = probe.next_line()?;
            match first {
                Some(mut line) => FieldCount::Exact(line.record()?.len()),
                None => FieldCount::Flexible,
            }
        } else {
            self.options.requested_field_count()
        };

        let options = self
            .options
            .clone()
            .headers(headers.map_or(Headers::None, Headers::Provided))
            .field_count(field_count);
        Ok((options, start))
    }

    /// Parse every chunk this worker claims and send batches as they fill.
    // #[gamma::skip(fn_value.unit, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
    fn run_worker(
        &self,
        input: &[u8],
        options: ParseOptions,
        splits: &Splits<'_>,
        work: &OrderedWork<'_>,
        sender: &SpscSender<Message>,
        recycled: &SpscReceiver<Batch>,
    ) {
        let mut chunk = work.claim(splits);
        if chunk.is_none() {
            return;
        }
        let parser = SliceReader::<F>::build(input, self.format, options);

        #[cfg(test)]
        let parser = injected_build_failure().map_or(parser, Err);

        let mut parser = match parser {
            Ok(parser) => parser,
            // Disconnecting instead would reach the consumer as an ordinary
            // end of stream, so the whole parse would return `Ok(())` having
            // produced neither records nor an error. Reporting it keeps the
            // ordered driver's behaviour identical to the unordered one's and
            // to the single-threaded path's.
            Err(error) => {
                drop(sender.send(Message::Failed(error)));
                return;
            }
        };

        #[cfg(test)]
        injected_panic();

        let mut pool = Vec::new();
        let mut batch = Batch::default();
        let mut spare_batches = QUEUE_DEPTH;
        while let Some((start, end)) = chunk {
            let end = end.map_or(ChunkEnd::Document(input), ChunkEnd::Boundary);
            let outcome = self.parse_chunk(&mut parser, start, end, &mut pool, &mut batch, |full, chunk_done| {
                // #[gamma::skip(cond.always_false, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
                if sender.send(Message::Batch { batch: full, chunk_done }).is_err() {
                    return Ok(BatchDisposition::Stop);
                }
                let Some(returned) = recycled_batch(recycled.try_recv(), &mut spare_batches, recycled) else {
                    return Ok(BatchDisposition::Stop);
                };
                Ok(BatchDisposition::Reuse(returned))
            });

            match outcome {
                Ok(true) => {}
                Ok(false) => {
                    let Ok(()) = sender.send(Message::ChunkDone) else {
                        return;
                    };
                }
                Err(error) => {
                    drop(sender.send(Message::Failed(error)));
                    return;
                }
            }
            // #[gamma::skip(assign_value.default, stmt.delete_assign, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
            chunk = work.claim(splits);
        }
    }

    /// Parse the records from `start` up to `end` in batches.
    ///
    /// Returns `Ok(true)` when the final batch carries `chunk_done = true`.
    /// Returns `Ok(false)` when no trailing batch carries it, such as for an
    /// empty chunk or an early stop.
    fn parse_chunk<E>(
        &self,
        parser: &mut SliceReader<'_, F>,
        start: Boundary,
        end: ChunkEnd<'_>,
        pool: &mut Vec<ByteRecord>,
        batch: &mut Batch,
        mut emit: E,
    ) -> Result<bool, Error>
    where
        E: FnMut(Batch, bool) -> Result<BatchDisposition, Error>,
    {
        parser.seek(start.into())?;
        let capacity = self.batch_records.get();
        // A record takes at least one byte, so a chunk smaller than a batch
        // reserves only what it can fill.
        let reserve = |batch: &mut Batch, from: usize| {
            let want = capacity.min(end.offset().saturating_sub(from));
            // #[gamma::skip(relational.lt_to_le, tag = "equivalent", reason = "At equal capacity, reserve(want-len) requests exactly the existing capacity and cannot allocate or change records.")]
            if batch.0.capacity() < want {
                batch.0.reserve(want - batch.0.len());
            }
        };
        reserve(batch, start.byte);

        let mut written = 0_usize;
        #[cfg(test)]
        let mut remaining_reads = end.offset().saturating_sub(start.byte).saturating_add(1);
        loop {
            #[cfg(test)]
            {
                assert!(remaining_reads != 0, "chunk parsing must consume bytes or finish at EOF");
                remaining_reads -= 1;
            }
            let record_end = if written < batch.0.len() {
                match parser.read_next_byte_record_into(&mut batch.0[written]) {
                    Ok(true) => Some(batch.0[written].byte_range().end),
                    Ok(false) => {
                        pool.extend(batch.0.drain(written..));
                        None
                    }
                    Err(error) => {
                        pool.extend(batch.0.drain(written..));
                        return emit_before_error(mem::take(batch), &mut emit, error).map(|()| false);
                    }
                }
            } else {
                let mut record = pool.pop().unwrap_or_default();
                match parser.read_next_byte_record_into(&mut record) {
                    Ok(true) => {
                        let r_end = record.byte_range().end;
                        batch.push(record);
                        Some(r_end)
                    }
                    Ok(false) => {
                        pool.push(record);
                        None
                    }
                    Err(error) => {
                        return emit_before_error(mem::take(batch), &mut emit, error).map(|()| false);
                    }
                }
            };
            let Some(record_end) = record_end else {
                break;
            };
            written += 1;

            // A record's extent includes its terminator, so the record that
            // ends at the next chunk's first byte is this chunk's last.
            let last = end.reached(record_end);
            if last || written >= capacity {
                // #[gamma::skip(cond.always_true, relational.lt_to_le, tag = "equivalent", reason = "written never exceeds len; when equal, draining len.. moves zero records and cannot change either Vec allocation.")]
                if written < batch.0.len() {
                    pool.extend(batch.0.drain(written..));
                }
                let stopped = !take_back(emit(mem::take(batch), last)?, batch, pool, capacity);
                // #[gamma::skip(cond.always_false, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
                if last {
                    // #[gamma::skip(literal.bool_flip, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
                    return Ok(true);
                }
                // #[gamma::skip(cond.always_false, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
                if stopped {
                    return Ok(false);
                }
                written = 0;
                reserve(batch, record_end);
            }
        }

        if written > 0 {
            let disposition = emit(mem::take(batch), true)?;
            // #[gamma::skip(call_result.default, tag = "equivalent", reason = "The final batch must be recycled, but the returned stop flag is deliberately unused after the chunk ends.")]
            let _ = take_back(disposition, batch, pool, capacity);
            return Ok(true);
        }
        Ok(false)
    }
}

fn parse_collect_chunk<F: CsvFormat>(
    parser: &mut SliceReader<'_, F>,
    start: Boundary,
    end: ChunkEnd<'_>,
) -> Result<Vec<ByteRecord>, Error> {
    // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "Production callers pass scanner-produced in-input boundaries with field zero and options whose headers/field count were resolved by prepare; seek has no remaining fallible discovery.")]
    parser.seek(start.into())?;
    let chunk_bytes = end.offset().saturating_sub(start.byte);
    let mut records = Vec::new();
    loop {
        let mut record = ByteRecord::new();
        if
        // #[gamma::skip(cond.always_false, reason = "interrupted campaign: timeout or out of memory")]
        !parser.read_next_byte_record_into(&mut record)? {
            // #[gamma::skip(loop.break_to_continue, reason = "interrupted campaign: timeout or out of memory")]
            break;
        }
        let record_end = record.byte_range().end;
        #[cfg(test)]
        assert!(
            !record.byte_range().is_empty(),
            "a successfully collected record must consume input"
        );
        let last = end.reached(record_end);
        records.push(record);
        if last {
            break;
        }
        if records.len() == 16 {
            let observed = record_end.saturating_sub(start.byte);
            let estimate = chunk_bytes
                .saturating_mul(16)
                .checked_div(observed)
                .expect("successfully collected records consume input after the start boundary");
            let estimate = estimate.saturating_add(estimate >> 4).min(chunk_bytes);
            records.reserve(estimate.saturating_sub(records.len()));
        }
    }
    Ok(records)
}

fn record_collect_error(chunk_index: usize, error: Error, earliest_error: &AtomicUsize, first_error: &Mutex<Option<(usize, Error)>>) {
    earliest_error.fetch_min(chunk_index, Ordering::Release);
    let mut guard = first_error.lock().unwrap_or_else(PoisonError::into_inner);
    if guard.as_ref().is_none_or(|(existing, _)| chunk_index < *existing) {
        *guard = Some((chunk_index, error));
    }
}

enum CollectPhase2 {
    Waiting,
    Assemble(Arc<DisjointVecBuilder<ByteRecord>>),
    Abort,
}

struct CollectState {
    expected: usize,
    arrived: usize,
    panicked: bool,
    phase2: CollectPhase2,
}

struct CollectCoordinator {
    state: Mutex<CollectState>,
    cv: Condvar,
    #[cfg(test)]
    notifications: AtomicUsize,
}

fn abort_collect_scan(coordinator: &CollectCoordinator, splits: &Splits<'_>) {
    coordinator.abort();
    splits.abandon();
}

impl CollectCoordinator {
    fn new() -> Self {
        Self {
            state: Mutex::new(CollectState {
                expected: 0,
                arrived: 0,
                panicked: false,
                phase2: CollectPhase2::Waiting,
            }),
            cv: Condvar::new(),
            #[cfg(test)]
            notifications: AtomicUsize::new(0),
        }
    }

    fn wait_phase1(&self, expected: usize) -> bool {
        let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        guard.expected = expected;
        // #[gamma::skip(logical.and_remove_left, logical.and_to_or, relational.lt_to_le, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
        while guard.arrived < guard.expected && !guard.panicked {
            // #[gamma::skip(stmt.delete_assign, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
            #[cfg(not(test))]
            {
                guard = self.cv.wait(guard).unwrap_or_else(PoisonError::into_inner);
            }
            #[cfg(test)]
            {
                let (next, timeout) = self
                    .cv
                    .wait_timeout(guard, std::time::Duration::from_secs(10))
                    .unwrap_or_else(PoisonError::into_inner);
                assert!(!timeout.timed_out(), "collection did not finish or report its panic");
                guard = next;
            }
        }
        guard.panicked
    }

    // #[gamma::skip(fn_value.unit, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
    fn begin_phase2(&self, builder: Arc<DisjointVecBuilder<ByteRecord>>) {
        let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        // #[gamma::skip(stmt.delete_assign, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
        guard.phase2 = CollectPhase2::Assemble(builder);
        // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
        self.cv.notify_all();
        #[cfg(test)]
        self.notifications.fetch_add(1, Ordering::Relaxed);
    }

    // #[gamma::skip(fn_value.unit, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
    fn abort(&self) {
        let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        // #[gamma::skip(stmt.delete_assign, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
        guard.phase2 = CollectPhase2::Abort;
        // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
        self.cv.notify_all();
        #[cfg(test)]
        self.notifications.fetch_add(1, Ordering::Relaxed);
    }
}

struct CollectPhaseGuard<'a> {
    coordinator: &'a CollectCoordinator,
    completed: bool,
}

impl<'a> CollectPhaseGuard<'a> {
    const fn new(coordinator: &'a CollectCoordinator) -> Self {
        Self {
            coordinator,
            completed: false,
        }
    }

    fn finish_phase1(&mut self) -> CollectPhase2 {
        self.completed = true;
        let mut guard = self.coordinator.state.lock().unwrap_or_else(PoisonError::into_inner);
        // #[gamma::skip(assign.add_to_sub, literal.int_decrement, stmt.delete_assign, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
        guard.arrived += 1;
        // #[gamma::skip(cond.always_false, cond.negate, relational.eq_to_ne, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
        if guard.arrived == guard.expected {
            // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
            self.coordinator.cv.notify_all();
            #[cfg(test)]
            self.coordinator.notifications.fetch_add(1, Ordering::Relaxed);
        }
        loop {
            match &guard.phase2 {
                CollectPhase2::Waiting => {
                    // #[gamma::skip(stmt.delete_assign, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
                    #[cfg(not(test))]
                    {
                        guard = self.coordinator.cv.wait(guard).unwrap_or_else(PoisonError::into_inner);
                    }
                    #[cfg(test)]
                    {
                        let (next, timeout) = self
                            .coordinator
                            .cv
                            .wait_timeout(guard, std::time::Duration::from_secs(10))
                            .unwrap_or_else(PoisonError::into_inner);
                        assert!(!timeout.timed_out(), "collector was neither assembled nor aborted");
                        guard = next;
                    }
                }
                CollectPhase2::Assemble(builder) => {
                    return CollectPhase2::Assemble(Arc::clone(builder));
                }
                CollectPhase2::Abort => return CollectPhase2::Abort,
            }
        }
    }
}

impl Drop for CollectPhaseGuard<'_> {
    // #[gamma::skip(fn_value.unit, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
    fn drop(&mut self) {
        // #[gamma::skip(cond.always_false, cond.negate, unary.remove_not, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
        if !self.completed {
            let mut guard = self.coordinator.state.lock().unwrap_or_else(PoisonError::into_inner);
            guard.panicked = true;
            guard.arrived += 1;
            // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
            self.coordinator.cv.notify_all();
            #[cfg(test)]
            self.coordinator.notifications.fetch_add(1, Ordering::Relaxed);
        }
    }
}

// #[gamma::skip(fn_value.some_default, reason = "interrupted campaign: timeout or out of memory")]
fn recycled_batch(ready: Result<Batch, SpscTryRecvError>, spare_batches: &mut usize, recycled: &SpscReceiver<Batch>) -> Option<Batch> {
    match ready {
        Ok(returned) => Some(returned),
        // #[gamma::skip(literal.int_increment, match_guard.always_false, match_guard.negate, relational.ne_to_eq, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
        Err(SpscTryRecvError::Empty) if *spare_batches != 0 => {
            *spare_batches -= 1;
            Some(Batch::default())
        }
        Err(SpscTryRecvError::Empty) => recycled.recv().ok(),
        Err(SpscTryRecvError::Disconnected) => None,
    }
}

/// Keep the container that `emit` returned as the next batch.
///
/// Retains up to `capacity` records in place for reuse and moves any overflow
/// into `pool`. Returns `false` if `emit` asked to stop.
fn take_back(disposition: BatchDisposition, batch: &mut Batch, pool: &mut Vec<ByteRecord>, capacity: usize) -> bool {
    match disposition {
        BatchDisposition::Reuse(mut returned) => {
            // #[gamma::skip(relational.gt_to_ge, tag = "equivalent", reason = "At equal length, drain(capacity..) is empty and changes neither records nor either Vec allocation.")]
            if returned.0.len() > capacity {
                pool.extend(returned.0.drain(capacity..));
            }
            *batch = returned;
            true
        }
        BatchDisposition::Stop => false,
    }
}

/// Deliver the records parsed before a failure, then report the failure.
///
/// A serial `SliceReader` yields every record parsed before returning the error
/// for the failing record. Emitting the partial batch here gives the parallel
/// path that same sequence to uphold its serial equivalence contract.
fn emit_before_error<E>(batch: Batch, emit: &mut E, error: Error) -> Result<(), Error>
where
    E: FnMut(Batch, bool) -> Result<BatchDisposition, Error>,
{
    if batch.is_empty() {
        return Err(error);
    }
    match emit(batch, false)? {
        BatchDisposition::Reuse(_) => Err(error),
        BatchDisposition::Stop => Ok(()),
    }
}

/// Drain the workers in chunk order and pass every batch to `consume`.
///
/// Consuming in order reports the failure at the lowest byte offset. Every
/// earlier chunk finishes first, so the first failure seen is the first failure
/// in the document.
#[expect(
    clippy::needless_pass_by_value,
    reason = "dropping the receivers when this returns early disconnects the workers' channels, so a worker blocked on a send stops before it is joined; a borrow would leave it blocked and the join would deadlock"
)]
fn drain<C, E>(
    receivers: Vec<SpscReceiver<Message>>,
    returns: &[SpscSender<Batch>],
    owners: &ChunkOwners,
    splits: &Splits<'_>,
    consume: &mut C,
) -> Result<(), E>
where
    C: FnMut(&mut Vec<ByteRecord>) -> Result<(), E>,
    E: From<Error>,
{
    for chunk in (0..).take_while(|&chunk| splits.exists(chunk)) {
        let Some(worker) = owners.wait_owner(chunk) else {
            return Ok(());
        };
        let receiver = &receivers[worker];
        loop {
            match receiver.recv() {
                Ok(Message::Batch { mut batch, chunk_done }) => {
                    consume(&mut batch.0)?;
                    // A batch the consumer left records in goes back for its
                    // buffers to be refilled; a full return queue just means
                    // the worker is not short of them.
                    drop(returns[worker].try_send(batch));
                    // #[gamma::skip(cond.always_true, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
                    if chunk_done {
                        break;
                    }
                }
                Ok(Message::ChunkDone) => break,
                Ok(Message::Failed(error)) => return Err(E::from(error)),
                // A worker's sender is dropped without a `ChunkDone` or a
                // `Failed` when the worker stopped early, in response to
                // cancellation or to this consumer having already gone away,
                // or when the worker panicked. A build or parse failure sends
                // `Failed` rather than disconnecting. A disconnect here hides
                // no panic either, because `join_worker` re-raises it once
                // draining ends.
                Err(_) => return Ok(()),
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use core::num::NonZeroUsize;
    use std::panic::{self, AssertUnwindSafe};
    use std::sync::{Mutex, MutexGuard, PoisonError};

    use coseva_unsafe::sync::SpscTrySendError;

    use super::{
        Batch, BatchDisposition, ChunkEnd, ChunkOwners, Error, ErrorKind, INJECT_ASSEMBLY_PANIC, INJECT_SPAWN_PANIC,
        INJECT_WORKER_BUILD_FAILURE, INJECT_WORKER_PANIC, InjectedPanic, ParallelParser, SPAWNS_BEFORE_REFUSAL, SliceReader, Splits,
        WorkerCount, io, requested_chunks, spsc_channel, worker_channel,
    };
    use crate::config::{FieldCount, FormatOptions, Headers, ParseOptions};
    use crate::format::Csv;
    use crate::{ByteRecord, Location};

    #[test]
    fn recycling_handles_arrivals_and_disconnections_after_an_empty_probe() {
        let (returns, recycled) = spsc_channel(1);
        let mut spares = super::QUEUE_DEPTH;
        for remaining in (0..super::QUEUE_DEPTH).rev() {
            let empty = recycled.try_recv();
            let batch = super::recycled_batch(empty, &mut spares, &recycled).expect("an empty queue can use a spare");
            assert!(batch.is_empty());
            assert_eq!(spares, remaining);
        }

        for arrives_after_probe in [false, true] {
            let empty = recycled.try_recv();
            let mut record = ByteRecord::new();
            record.push_field(b"returned");
            returns.send(Batch(vec![record])).expect("return a used batch");
            let ready = if arrives_after_probe { empty } else { recycled.try_recv() };
            let batch = super::recycled_batch(ready, &mut spares, &recycled).expect("the arriving batch is reused");
            assert_eq!(batch.0[0].get(0), Some(b"returned".as_slice()));
            assert_eq!(spares, 0);
        }

        let empty = recycled.try_recv();
        drop(returns);
        assert!(super::recycled_batch(empty, &mut spares, &recycled).is_none());
        assert!(super::recycled_batch(recycled.try_recv(), &mut spares, &recycled).is_none());
    }

    #[test]
    fn ordered_workers_report_parse_errors_and_stop_after_consumer_disconnection() {
        let _serial = INJECTION.lock().unwrap_or_else(PoisonError::into_inner);
        for input in [b"a\nb\nc\n".as_slice(), b"a\nbad\"quote\n".as_slice()] {
            for disconnected in [false, true] {
                let options = ParseOptions::new().headers(Headers::None);
                let parser = ParallelParser::<Csv>::builder(options.clone()).batch_records(2).build().unwrap();
                let start = super::split::Boundary {
                    byte: 0,
                    line: 1,
                    record: 0,
                };
                let splits = Splits::from_boundaries(input, &[start]);
                let cursor = super::AtomicUsize::new(0);
                let owners = ChunkOwners::new(splits.most_chunks(), 1);
                let work = super::OrderedWork {
                    cursor: &cursor,
                    owners: &owners,
                    worker: 0,
                };
                let (sender, receiver) = spsc_channel(4);
                let receiver = (!disconnected).then_some(receiver);
                let (_returns, recycled) = spsc_channel(1);
                parser.run_worker(input, options, &splits, &work, &sender, &recycled);
                drop(sender);
                if let Some(receiver) = receiver {
                    let mut records = 0;
                    let mut failed = false;
                    let mut saw_done = false;
                    for message in receiver {
                        match message {
                            super::Message::Batch { batch, chunk_done } => {
                                records += batch.len();
                                if chunk_done {
                                    assert!(!failed);
                                    saw_done = true;
                                }
                            }
                            super::Message::Failed(error) => {
                                assert_eq!(error.location().byte, 5);
                                failed = true;
                            }
                            super::Message::ChunkDone => {
                                assert!(!failed);
                                saw_done = true;
                            }
                        }
                    }
                    assert_eq!(failed, input.contains(&b'"'));
                    assert_eq!(saw_done, !failed);
                    assert_eq!(records, if failed { 1 } else { 3 });
                }
            }
        }
    }

    #[test]
    fn an_ordered_worker_completes_an_empty_document_without_emitting_a_batch() {
        let _serial = INJECTION.lock().unwrap_or_else(PoisonError::into_inner);
        let input = b"";
        let options = ParseOptions::new().headers(Headers::None);
        let parser = ParallelParser::builder_with_options(FormatOptions::CSV, options.clone())
            .batch_records(2)
            .build()
            .unwrap();
        let start = super::split::Boundary {
            byte: 0,
            line: 1,
            record: 0,
        };
        let splits = Splits::from_boundaries(input, &[start]);
        let cursor = super::AtomicUsize::new(0);
        let owners = ChunkOwners::new(splits.most_chunks(), 1);
        let work = super::OrderedWork {
            cursor: &cursor,
            owners: &owners,
            worker: 0,
        };
        let (sender, receiver) = spsc_channel(2);
        let (_returns, recycled) = spsc_channel(1);
        parser.run_worker(input, options, &splits, &work, &sender, &recycled);
        drop(sender);
        let mut messages = receiver.into_iter();
        assert!(matches!(messages.next(), Some(super::Message::ChunkDone)));
        assert!(messages.next().is_none());
    }

    #[test]
    fn an_ordered_worker_stops_when_its_recycling_channel_disconnects() {
        let _serial = INJECTION.lock().unwrap_or_else(PoisonError::into_inner);
        let source = b"a\nb\nc\n";
        let options = ParseOptions::new().headers(Headers::None);
        let parser = ParallelParser::<Csv>::builder(options.clone())
            .batch_records(1)
            .build()
            .expect("parallel parser");
        let start = super::split::Boundary {
            byte: 0,
            line: 1,
            record: 0,
        };
        let splits = Splits::from_boundaries(source, &[start]);
        let cursor = super::AtomicUsize::new(0);
        let owners = ChunkOwners::new(splits.most_chunks(), 1);
        let work = super::OrderedWork {
            cursor: &cursor,
            owners: &owners,
            worker: 0,
        };
        let (sender, receiver) = spsc_channel(2);
        let (returns, recycled) = spsc_channel(1);
        drop(returns);
        parser.run_worker(source, options, &splits, &work, &sender, &recycled);
        drop(sender);
        let mut messages = receiver.into_iter();
        let Some(super::Message::Batch { batch, chunk_done: false }) = messages.next() else {
            panic!("the worker sends the first batch");
        };
        assert_eq!(batch.len(), 1);
        assert_eq!(batch.0[0].get(0), Some(b"a".as_slice()));
        assert!(matches!(messages.next(), Some(super::Message::ChunkDone)));
        assert!(messages.next().is_none());
    }

    static INJECTION: Mutex<()> = Mutex::new(());

    struct InjectionGuard {
        flag: &'static std::thread::LocalKey<core::cell::Cell<bool>>,
        #[expect(dead_code, reason = "held for its lifetime")]
        lock: MutexGuard<'static, ()>,
    }

    impl InjectionGuard {
        fn arm(flag: &'static std::thread::LocalKey<core::cell::Cell<bool>>) -> Self {
            let lock = INJECTION.lock().unwrap_or_else(PoisonError::into_inner);
            flag.set(true);
            Self { flag, lock }
        }
    }

    impl Drop for InjectionGuard {
        fn drop(&mut self) {
            self.flag.set(false);
        }
    }

    /// A worker whose parser cannot be built must report the failure instead of
    /// abandoning its chunk. Dropping the sender makes the consumer see a
    /// normal end of stream. That caused `for_each_batch` to return `Ok(())`
    /// with no records and no error, which lost data silently. The ordered path
    /// now returns `Err` just like the unordered and single-threaded paths.
    #[test]
    fn a_worker_that_cannot_build_its_parser_reports_an_error_rather_than_no_records() {
        let _guard = InjectionGuard::arm(&INJECT_WORKER_BUILD_FAILURE);

        let input = b"city,pop\nBoston,650706\nAustin,961855\nDenver,715522\n";
        let parser = ParallelParser::<Csv>::builder(ParseOptions::new())
            .threads(2)
            .parallel_threshold(0)
            .build()
            .expect("valid parallel configuration");

        let mut seen = 0_usize;
        let error: Error = parser
            .for_each_batch(input, |batch| {
                seen += batch.len();
                Ok::<(), Error>(())
            })
            .expect_err("a worker build failure must not be reported as a clean parse");

        assert_eq!(error.kind(), ErrorKind::Configuration);
        assert_eq!(error.to_string(), "injected worker build failure");
        assert_eq!(seen, 0);
        let error = parser.byte_records(input).expect_err("collector build failure");
        assert_eq!(error.kind(), ErrorKind::Configuration);
        assert_eq!(error.to_string(), "injected worker build failure");
    }

    #[test]
    fn an_exhausted_ordered_worker_does_not_build_a_parser_or_send_an_error() {
        let _guard = InjectionGuard::arm(&INJECT_WORKER_BUILD_FAILURE);
        let input = b"x\n";
        let options = ParseOptions::new().headers(Headers::None);
        let parser = ParallelParser::<Csv>::builder(options.clone()).build().unwrap();
        let splits = Splits::new(
            input,
            super::FormatOptions::CSV.dialect,
            super::Boundary {
                byte: 0,
                line: 1,
                record: 0,
            },
            1,
        );
        let cursor = super::AtomicUsize::new(0);
        let owners = super::ChunkOwners::new(splits.most_chunks(), 1);
        let work = super::OrderedWork {
            cursor: &cursor,
            owners: &owners,
            worker: 0,
        };
        assert!(work.claim(&splits).is_some());
        let channel = super::worker_channel();
        parser.run_worker(input, options, &splits, &work, &channel.sender, &channel.recycled);
        assert!(matches!(channel.receiver.try_recv(), Err(super::SpscTryRecvError::Empty)));
    }

    #[test]
    fn a_worker_panic_reaches_the_caller_with_its_own_payload() {
        let _guard = InjectionGuard::arm(&INJECT_WORKER_PANIC);

        let input = b"city,pop\nBoston,650706\nAustin,961855\nDenver,715522\n";
        let parser = ParallelParser::<Csv>::builder(ParseOptions::new())
            .threads(2)
            .parallel_threshold(0)
            .build()
            .expect("valid parallel configuration");

        let payload = panic::catch_unwind(AssertUnwindSafe(|| parser.byte_records(input))).expect_err("the worker panicked");
        assert!(payload.downcast_ref::<InjectedPanic>().is_some());
        let payload = panic::catch_unwind(AssertUnwindSafe(|| parser.for_each_batch(input, |_| Ok::<(), Error>(()))))
            .expect_err("the ordered worker panicked");
        assert!(payload.downcast_ref::<InjectedPanic>().is_some());
    }

    #[test]
    fn a_scanner_panic_keeps_its_payload_even_when_worker_creation_is_refused() {
        let _guard = InjectionGuard::arm(&INJECT_SPAWN_PANIC);
        let input = b"x\n".repeat(128);
        let parser = ParallelParser::<Csv>::builder(ParseOptions::new().headers(Headers::None))
            .threads(2)
            .parallel_threshold(0)
            .build()
            .unwrap();
        for collect in [false, true] {
            for refusal in [None, Some(1)] {
                INJECT_SPAWN_PANIC.set(true);
                SPAWNS_BEFORE_REFUSAL.set(refusal);
                let payload = panic::catch_unwind(AssertUnwindSafe(|| {
                    if collect {
                        parser.byte_records(&input).map(|_| ())
                    } else {
                        parser.for_each_batch(&input, |_| Ok::<(), Error>(()))
                    }
                }))
                .expect_err("scanner panic");
                SPAWNS_BEFORE_REFUSAL.set(None);
                assert!(payload.downcast_ref::<InjectedPanic>().is_some());
            }
        }
    }

    #[test]
    fn a_phase_two_worker_panic_retains_its_payload() {
        let _guard = InjectionGuard::arm(&INJECT_ASSEMBLY_PANIC);
        let input = b"x\n".repeat(128);
        let parser = ParallelParser::<Csv>::builder(ParseOptions::new().headers(Headers::None))
            .threads(2)
            .parallel_threshold(0)
            .build()
            .unwrap();
        let payload = panic::catch_unwind(AssertUnwindSafe(|| parser.byte_records(&input))).expect_err("assembly worker panic");
        assert!(payload.downcast_ref::<InjectedPanic>().is_some());
    }

    /// A system that refuses a thread fails the parse with an I/O error. It
    /// must not panic, and it must not hang on the threads it already started.
    /// The refusal falls on the boundary scan, the first worker, and a later
    /// worker in turn.
    #[test]
    fn a_refused_thread_is_an_error_on_every_entry_point() {
        let _serialized = INJECTION.lock().unwrap_or_else(PoisonError::into_inner);
        let record_count = if cfg!(miri) { 256 } else { 4_000 };
        let input = "7,x\n".repeat(record_count);
        let parser = ParallelParser::<Csv>::builder(ParseOptions::new().headers(Headers::None))
            .threads(4)
            .parallel_threshold(0)
            .build()
            .expect("valid parallel configuration");
        let refused = ErrorKind::Io(io::ErrorKind::WouldBlock);

        for allowed in [0, 1, 3] {
            SPAWNS_BEFORE_REFUSAL.set(Some(allowed));
            let error = parser
                .for_each_batch(input.as_bytes(), |_| Ok::<(), Error>(()))
                .expect_err("for_each_batch reports the refusal");
            assert_eq!(error.kind(), refused, "for_each_batch after {allowed} spawns");

            SPAWNS_BEFORE_REFUSAL.set(Some(allowed));
            let error = parser
                .for_each_record(input.as_bytes(), |_| Ok::<(), Error>(()))
                .expect_err("for_each_record reports the refusal");
            assert_eq!(error.kind(), refused, "for_each_record after {allowed} spawns");

            SPAWNS_BEFORE_REFUSAL.set(Some(allowed));
            let error = parser
                .fold(input.as_bytes(), || (), |(), _| Ok::<(), Error>(()))
                .expect_err("fold reports the refusal");
            assert_eq!(error.kind(), refused, "fold after {allowed} spawns");
            SPAWNS_BEFORE_REFUSAL.set(Some(allowed));
            let error = parser.byte_records(input.as_bytes()).expect_err("collector refusal");
            assert_eq!(error.kind(), refused, "byte_records after {allowed} spawns");
        }

        let records = parser.byte_records(input.as_bytes()).expect("parses once threads start");
        assert_eq!(records.len(), record_count);
    }

    #[test]
    fn scheduling_limits_are_exact() {
        let parser = ParallelParser::<Csv>::builder(ParseOptions::new())
            .build()
            .expect("valid parallel configuration");
        assert_eq!(parser.batch_records.get(), 4_096);
        let one = WorkerCount::requested(NonZeroUsize::MIN);
        let three = WorkerCount::requested(NonZeroUsize::new(3).expect("three is non-zero"));
        assert_eq!(requested_chunks(one), 16);
        assert_eq!(requested_chunks(three), 48);
        assert!(!ChunkEnd::Document(b"abc").reached(2));
        assert!(ChunkEnd::Document(b"abc").reached(3));
        assert!(!ChunkEnd::Boundary(4).reached(3));
        assert!(ChunkEnd::Boundary(4).reached(4));

        let channel = worker_channel();
        for _ in 0..4 {
            channel
                .sender
                .try_send(super::Message::ChunkDone)
                .expect("the forward queue has four slots");
        }
        assert!(matches!(
            channel.sender.try_send(super::Message::ChunkDone),
            Err(SpscTrySendError::Full(_))
        ));
        for _ in 0..5 {
            channel.returns.try_send(Batch::new()).expect("the return queue has five slots");
        }
        assert!(matches!(channel.returns.try_send(Batch::new()), Err(SpscTrySendError::Full(_))));
    }

    #[test]
    fn serial_fallback_uses_one_thread_or_strictly_below_threshold() {
        let parser = ParallelParser::<Csv>::builder(ParseOptions::new())
            .parallel_threshold(10)
            .build()
            .expect("valid parallel configuration");
        let start = super::split::Boundary {
            byte: 3,
            line: 1,
            record: 0,
        };
        let one = WorkerCount::requested(NonZeroUsize::MIN);
        let two = WorkerCount::requested(NonZeroUsize::new(2).expect("two is non-zero"));
        assert!(parser.uses_serial_fallback(&[0; 13], start, one));
        assert!(parser.uses_serial_fallback(&[0; 12], start, two));
        assert!(!parser.uses_serial_fallback(&[0; 13], start, two));
    }

    #[test]
    fn serial_batch_consumers_succeed_or_return_their_error_exactly() {
        type Consumer<'a> = dyn FnMut(&mut Vec<ByteRecord>) -> Result<(), Error> + 'a;
        let _serial = INJECTION.lock().unwrap_or_else(PoisonError::into_inner);
        let input = b"a\nb\n".repeat(32);
        for (threads, refuse, allowed) in [
            (1, false, None),
            (1, true, None),
            (2, false, None),
            (2, true, None),
            (2, false, Some(0)),
            (2, false, Some(1)),
        ] {
            let parser = ParallelParser::<Csv>::builder(ParseOptions::new().headers(Headers::None))
                .threads(threads)
                .parallel_threshold(0)
                .build()
                .expect("valid parallel configuration");
            let mut records = 0;
            let mut consume = |batch: &mut Vec<ByteRecord>| {
                records += batch.len();
                if refuse {
                    Err(Error::detailed(ErrorKind::Configuration, "refused"))
                } else {
                    Ok(())
                }
            };
            SPAWNS_BEFORE_REFUSAL.set(allowed);
            let result = parser.for_each_batch(input.as_slice(), &mut consume as &mut Consumer<'_>);
            SPAWNS_BEFORE_REFUSAL.set(None);
            if allowed.is_some() {
                assert_eq!(
                    result.expect_err("the thread was refused").kind(),
                    ErrorKind::Io(io::ErrorKind::WouldBlock),
                );
            } else if refuse {
                assert_eq!(result.expect_err("consumer refusal").to_string(), "refused");
                assert!(records > 0);
            } else {
                result.expect("the consumer accepts the records");
                assert_eq!(records, 64);
            }
        }
    }

    #[test]
    fn an_empty_match_first_document_has_no_records_or_latched_width() {
        let parser = ParallelParser::<Csv>::builder(ParseOptions::new().headers(Headers::None).field_count(FieldCount::MatchFirst))
            .threads(1)
            .build()
            .unwrap();
        let records = parser.byte_records(b"".as_slice()).expect("empty document");
        assert_eq!(records, []);
        let (options, start) = parser.prepare(b"").expect("no first data record");
        assert_eq!(options.requested_field_count(), FieldCount::Flexible);
        assert_eq!(start.byte, 0);
        let (options, start) = parser.prepare(b"a,b\nc,d\n").unwrap();
        assert_eq!(options.requested_field_count(), FieldCount::Exact(2));
        assert_eq!(start.byte, 0);
        assert_eq!(
            parser.byte_records(b"a,b\nc\n".as_slice()).unwrap_err().kind(),
            ErrorKind::FieldCountMismatch { expected: 2, actual: 1 },
        );
    }

    #[test]
    fn eof_flushes_a_partial_batch_before_an_expected_chunk_boundary() {
        let input = b"a\nb\n";
        let options = ParseOptions::new().headers(Headers::None);
        let parser = ParallelParser::<Csv>::builder(options.clone()).build().unwrap();
        let mut slice = SliceReader::<Csv>::new(input, options).unwrap();
        let mut records = Vec::new();
        parser
            .parse_chunk(
                &mut slice,
                super::split::Boundary {
                    byte: 0,
                    line: 1,
                    record: 0,
                },
                ChunkEnd::Boundary(input.len() + 1),
                &mut Vec::new(),
                &mut Batch::default(),
                |batch, _| {
                    records.extend(batch.0);
                    Ok(BatchDisposition::Stop)
                },
            )
            .expect("EOF delivers the pending records");
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].get(0), Some(b"a".as_slice()));
        assert_eq!(records[1].get(0), Some(b"b".as_slice()));

        let _serial = INJECTION.lock().unwrap_or_else(PoisonError::into_inner);
        let start = super::split::Boundary {
            byte: 0,
            line: 1,
            record: 0,
        };
        let splits = Splits::from_boundaries(
            input,
            &[
                start,
                super::split::Boundary {
                    byte: input.len() + 1,
                    line: 3,
                    record: 2,
                },
            ],
        );
        let cursor = super::AtomicUsize::new(0);
        let owners = ChunkOwners::new(splits.most_chunks(), 1);
        let work = super::OrderedWork {
            cursor: &cursor,
            owners: &owners,
            worker: 0,
        };
        let (sender, receiver) = spsc_channel(4);
        let (_returns, recycled) = spsc_channel(1);
        parser.run_worker(
            input,
            ParseOptions::new().headers(Headers::None),
            &splits,
            &work,
            &sender,
            &recycled,
        );
        drop(sender);
        let mut messages = receiver.into_iter();
        let Some(super::Message::Batch { batch, chunk_done: true }) = messages.next() else {
            panic!("EOF must flush the partial batch with chunk_done");
        };
        assert_eq!(batch.len(), 2);
        let Some(super::Message::Failed(error)) = messages.next() else {
            panic!("the subsequent impossible boundary must fail");
        };
        assert_eq!(error.kind(), ErrorKind::Configuration);
        assert!(messages.next().is_none());
    }

    #[test]
    fn chunk_delivery_handles_reuse_stop_and_refusal_at_both_ending_kinds() {
        for behavior in 0..3 {
            let emit: fn(Batch, bool) -> Result<BatchDisposition, Error> = match behavior {
                0 => |batch, _| {
                    assert!(!batch.is_empty());
                    Ok(BatchDisposition::Reuse(batch))
                },
                1 => |_, _| Ok(BatchDisposition::Stop),
                _ => |_, _| Err(Error::detailed(ErrorKind::Configuration, "consumer refusal")),
            };
            for input in [b"a\nb\n".as_slice(), b"a\nbad\"quote\n", b""] {
                for capacity in [1, 8] {
                    for past_eof in [false, true] {
                        let options = ParseOptions::new().headers(Headers::None);
                        let parser = ParallelParser::<Csv>::builder(options.clone())
                            .batch_records(capacity)
                            .build()
                            .unwrap();
                        let mut slice = SliceReader::<Csv>::new(input, options).unwrap();
                        let end = if past_eof {
                            ChunkEnd::Boundary(input.len() + 1)
                        } else {
                            ChunkEnd::Document(input)
                        };
                        let result = parser.parse_chunk(
                            &mut slice,
                            super::split::Boundary {
                                byte: 0,
                                line: 1,
                                record: 0,
                            },
                            end,
                            &mut Vec::new(),
                            &mut Batch::default(),
                            emit,
                        );
                        if behavior == 2 && !input.is_empty() {
                            assert_eq!(result.unwrap_err().kind(), ErrorKind::Configuration);
                        } else if behavior == 0 && input.contains(&b'"') {
                            assert_eq!(result.unwrap_err().kind(), ErrorKind::UnexpectedQuote);
                        } else {
                            result.unwrap();
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn an_error_after_a_partial_batch_respects_reuse_stop_and_consumer_failure() {
        for empty in [false, true] {
            for action in 0..3 {
                let mut records = Vec::new();
                if !empty {
                    records.push(ByteRecord::new());
                }
                let mut calls = 0;
                let result = super::emit_before_error(
                    Batch(records),
                    &mut |batch, _| {
                        calls += 1;
                        match action {
                            0 => Ok(BatchDisposition::Reuse(batch)),
                            1 => Ok(BatchDisposition::Stop),
                            _ => Err(Error::new(ErrorKind::InvalidValue, Location::UNKNOWN)),
                        }
                    },
                    Error::new(ErrorKind::InvalidDigit, Location::UNKNOWN),
                );
                assert_eq!(calls, usize::from(!empty));
                if !empty && action == 1 {
                    result.expect("the consumer stops before the parse error");
                } else {
                    assert_eq!(
                        result.expect_err("the first applicable error is returned").kind(),
                        if !empty && action == 2 {
                            ErrorKind::InvalidValue
                        } else {
                            ErrorKind::InvalidDigit
                        },
                    );
                }
            }
        }
    }

    #[test]
    fn parse_chunk_obeys_batch_capacity_reuses_returns_and_skips_empty_emits() {
        let parser = ParallelParser::<Csv>::builder(ParseOptions::new().headers(Headers::None))
            .batch_records(2)
            .build()
            .expect("valid parallel configuration");
        let mut slice = SliceReader::<Csv>::new(b"a\nb\nc\nd\ne\n", ParseOptions::new().headers(Headers::None)).expect("valid input");
        let mut pool = Vec::new();
        let mut carried = Batch::default();
        let mut sizes = Vec::new();
        let mut returned = ByteRecord::new();
        returned.push_field(b"recycled");
        parser
            .parse_chunk(
                &mut slice,
                super::split::Boundary {
                    byte: 0,
                    line: 1,
                    record: 0,
                },
                ChunkEnd::Document(b"a\nb\nc\nd\ne\n"),
                &mut pool,
                &mut carried,
                |batch, _| {
                    sizes.push(batch.len());
                    Ok(BatchDisposition::Reuse(Batch(match sizes.len() {
                        1 => vec![returned.clone(); 4],
                        2 => Vec::new(),
                        _ => Vec::with_capacity(7),
                    })))
                },
            )
            .expect("the chunk parses");
        assert_eq!(sizes, [2, 2, 1]);
        assert_eq!(pool.len(), 1);
        assert_eq!(pool[0].get(0), Some(b"recycled".as_slice()));
        // The container handed back at the end of the chunk serves the next.
        assert!(carried.is_empty());
        assert_eq!(carried.0.capacity(), 7);

        // A two-record chunk does not reserve a whole default batch.
        let mut small = SliceReader::<Csv>::new(b"a\nb\n", ParseOptions::new().headers(Headers::None)).expect("valid input");
        let mut capacity = 0;
        ParallelParser::<Csv>::builder(ParseOptions::new().headers(Headers::None))
            .build()
            .expect("valid parallel configuration")
            .parse_chunk(
                &mut small,
                super::split::Boundary {
                    byte: 0,
                    line: 1,
                    record: 0,
                },
                ChunkEnd::Document(b"a\nb\n"),
                &mut Vec::new(),
                &mut Batch::default(),
                |batch, _| {
                    capacity = batch.0.capacity();
                    Ok(BatchDisposition::Reuse(batch))
                },
            )
            .expect("the chunk parses");
        assert!(capacity <= 4, "reserved {capacity} slots for two records");

        let mut empty = SliceReader::<Csv>::new(b"", ParseOptions::new().headers(Headers::None)).expect("valid empty input");
        let mut emits = 0;
        parser
            .parse_chunk(
                &mut empty,
                super::split::Boundary {
                    byte: 0,
                    line: 1,
                    record: 0,
                },
                ChunkEnd::Document(b""),
                &mut Vec::new(),
                &mut Batch::default(),
                |_, _| {
                    emits += 1;
                    Ok(BatchDisposition::Reuse(Batch::new()))
                },
            )
            .expect("an empty chunk is valid");
        assert_eq!(emits, 0);

        let mut emits = 0;
        let error = super::emit_before_error(
            Batch::new(),
            &mut |_, _| {
                emits += 1;
                Ok(BatchDisposition::Reuse(Batch::new()))
            },
            Error::detailed(ErrorKind::Configuration, "failed"),
        )
        .expect_err("the original error is returned");
        assert_eq!(error.to_string(), "failed");
        assert_eq!(emits, 0);
    }

    #[test]
    fn ordered_draining_handles_missing_assignments_disconnects_and_both_error_sources() {
        let start = super::split::Boundary {
            byte: 0,
            line: 1,
            record: 0,
        };
        for action in 0..5 {
            let (sender, receiver) = spsc_channel(2);
            let owners = ChunkOwners::new(1, 1);
            if action != 1 {
                owners.assign(0, 0);
            }
            owners.close_all();
            if action == 4 {
                sender
                    .send(super::Message::Failed(Error::new(ErrorKind::InvalidDigit, Location::UNKNOWN)))
                    .unwrap();
            } else if action != 1 && action != 2 {
                sender
                    .send(super::Message::Batch {
                        batch: Batch(vec![ByteRecord::new()]),
                        chunk_done: true,
                    })
                    .unwrap();
            }
            drop(sender);
            let (returns, recycled) = spsc_channel(1);
            let mut calls = 0;
            let result = super::drain(
                vec![receiver],
                &[returns],
                &owners,
                &Splits::from_boundaries(b"", &[start]),
                &mut |batch: &mut Vec<ByteRecord>| {
                    calls += 1;
                    assert_eq!(batch.len(), 1);
                    if action == 3 {
                        Err(Error::new(ErrorKind::InvalidValue, Location::UNKNOWN))
                    } else {
                        Ok::<(), Error>(())
                    }
                },
            );
            match action {
                3 => assert_eq!(result.expect_err("consumer failure").kind(), ErrorKind::InvalidValue),
                4 => assert_eq!(result.expect_err("worker failure").kind(), ErrorKind::InvalidDigit),
                _ => result.expect("normal completion or cancellation"),
            }
            assert_eq!(calls, usize::from(action == 0 || action == 3));
            assert_eq!(recycled.try_recv().is_ok(), action == 0);
        }
    }

    #[test]
    fn ordered_drain_preserves_order_and_returns_consumed_batches() {
        let (sender, receiver) = spsc_channel(2);
        let mut first = ByteRecord::new();
        first.push_field(b"first");
        sender
            .send(super::Message::Batch {
                batch: Batch(vec![first]),
                chunk_done: true,
            })
            .expect("send batch");
        drop(sender);

        let (give_back, recycled) = spsc_channel(1);
        let chunks = [super::split::Boundary {
            byte: 0,
            line: 1,
            record: 0,
        }];
        let mut seen = Vec::new();
        let owners = ChunkOwners::new(1, 1);
        owners.assign(0, 0);
        owners.close_all();
        super::drain(
            vec![receiver],
            &[give_back],
            &owners,
            &Splits::from_boundaries(b"", &chunks),
            &mut |batch| {
                seen.push(batch[0].get(0).expect("one field").to_vec());
                Ok::<(), Error>(())
            },
        )
        .expect("the drain completes");
        assert_eq!(seen, [b"first".to_vec()]);
        assert_eq!(recycled.try_recv().expect("the consumed batch is returned").len(), 1);
    }

    #[test]
    fn borrowed_parallel_path_forwards_the_exact_active_worker_width() {
        let input = b"a\nb\nc\nd\n";
        let parser = ParallelParser::<Csv>::builder(ParseOptions::new().headers(Headers::None))
            .threads(3)
            .parallel_threshold(0)
            .build()
            .expect("valid parallel configuration");
        parser.for_each_record::<_, Error>(input, |_| Ok(())).expect("the records parse");
        assert_eq!(super::unordered::LAST_DRIVE_THREADS.get(), 3);
    }
}
