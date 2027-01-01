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
//! thread in document order through bounded per-worker queues. Use it to build
//! an ordered `Vec` or to drive a consumer that is not [`Sync`].
//! [`ParallelParser::byte_records`] collects every record into a single ordered
//! `Vec` and retains the full result in memory rather than bounding its output
//! behind batch queues. Ownership and ordering carry a cost: workers copy every
//! field into owned records.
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
//!     .build()?;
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
//! The boundary pass splits well-formed input in an accepted format only at
//! true record starts, including when a quoted value contains a line ending,
//! so values with embedded line endings need no opt-out. Parsing starts as
//! early chunk boundaries become available rather than waiting for the whole
//! document to be partitioned.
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
//! On both streaming paths, parser-managed batch buffering is bounded by thread
//! count, batch record count, and queue depth rather than document size; actual
//! byte usage still depends on record contents and the configured [`Limits`],
//! and excludes any data retained by the caller.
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
//! A worker skips a callback when its pre-call check observes a failure fence
//! covering that record, but that check is not synchronized with callback
//! entry: a callback that already passed its check may still start or finish
//! after another worker lowers the fence. If side effects must stop in document
//! order at the exact failure, use [`ParallelParser::for_each_batch`].
//!
//! If a callback or worker panics, the calling thread resumes that panic with
//! its original payload after every worker stops. On the unordered path, the
//! panicking worker lowers the failure fence to the start of the document as it
//! unwinds, so sibling workers skip callbacks whose pre-call check observes the
//! lowered fence, while any callback that already passed its check may still
//! start or finish.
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
//! [`ByteRecord`]: crate::ByteRecord
//! [`Error`]: crate::Error
//! [`Escape::DoubleQuote`]: crate::config::Escape::DoubleQuote
//! [`Limits`]: crate::config::Limits
//! [`SliceReader`]: crate::stream::adapters::SliceReader

mod parallel_parser;
pub(crate) mod split;
pub(crate) mod unordered;

#[cfg(test)]
mod owner_model;

#[cfg(test)]
pub(crate) use parallel_parser::SPAWNS_BEFORE_REFUSAL;
#[cfg(feature = "parallel")]
pub(crate) use parallel_parser::available_worker_count;
use parallel_parser::{ChunkEnd, WorkerCount};
#[cfg(test)]
use parallel_parser::{ChunkOwners, INJECT_SPAWN_PANIC, InjectedPanic, UNASSIGNED_OWNER};
#[doc(inline)]
pub use parallel_parser::{ParallelParser, ParallelParserBuilder};
pub(crate) use parallel_parser::{join_worker, spawn_worker};
