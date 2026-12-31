// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Process a document's records on the worker threads, borrowed and unordered.
//!
//! This is the path for a caller that does not need records in document order
//! and does not need to keep them: a sum, a count, a filter that writes matches
//! somewhere. Each worker runs the caller's closure over [`Record`]s that
//! borrow its own parser, so nothing is copied into an owned record and nothing
//! is handed across a channel. The only shared state is the closure itself, a
//! chunk cursor, and one atomic that names the earliest failure, so
//! coordination is a few atomics rather than a queue per worker.
//!
//! Dropping the owned record and the queue is most of why this is worth having:
//! a serial borrowed parse is about twice as fast as a serial owned one on
//! narrow rows, because owning a record copies every field, and this keeps that
//! saving while spreading the parse across threads.
//!
//! # Per-worker state
//!
//! [`drive`] threads a worker-local accumulator of any type through the parse:
//! each worker builds its own with `init`, folds every record it parses into it
//! with `step`, and returns it, so a reduction touches no shared memory in the
//! hot loop. It is the difference between a parallel sum that scales and one
//! that serializes on a single contended cache line. [`for_each`] is that same
//! machine with the unit accumulator, for a closure that keeps no state of its
//! own.
//!
//! # Ordering and errors
//!
//! Records are delivered in no particular order, which is the freedom that lets
//! a worker run the closure the instant it has a record. The reported failure
//! is still deterministic: every chunk that begins before the earliest failure
//! is parsed to completion, so the error returned is the one a serial parse
//! would have stopped at — the lowest byte offset in the document — regardless
//! of which worker reached it first. A chunk that begins at or after that
//! offset is abandoned.
//!
//! The closure's side effects are not bounded the same way. Workers run
//! concurrently, so the closure may already have run for records after the
//! failure — after a framing error, even for fragments that a serial parse
//! never yields as records — before the worker that finds the failure lowers
//! the fence. Each worker checks the relaxed failure fence before invoking the
//! closure, so a callback whose pre-call check observes a covering fence is
//! skipped, while a callback that already passed its check may still start or
//! finish after the fence is lowered. A worker that panics lowers the fence to
//! the start of the document as it unwinds, so sibling workers skip callbacks
//! whose pre-call check observes the lowered fence, while any callback that
//! already passed its check may still start or finish.

use core::ops::ControlFlow;
use core::sync::atomic::{AtomicUsize, Ordering};
#[cfg(test)]
use std::cell::Cell;
use std::thread;

use crate::config::{FormatOptions, ParseOptions};
use crate::format::CsvFormat;
use crate::parallel::split::{Boundary, SplitCounter, Splits};
use crate::parallel::{ChunkEnd, WorkerCount, join_worker, spawn_worker};
use crate::stream::adapters::SliceReader;
use crate::{Error, Record};

/// The barrier's value when no worker has failed yet.
///
/// Every real chunk begins below this, so until a failure lowers it no chunk is
/// ever skipped.
pub(crate) const NO_FAILURE: usize = usize::MAX;

fn failure_barrier() -> AtomicUsize {
    AtomicUsize::new(NO_FAILURE)
}

/// Relaxed pre-call fence check: returns `true` when this worker observes a
/// failure at or before `start`.
///
/// Because this load is relaxed and not synchronized with callback entry, it
/// prevents invoking `step` once the fence is observed but does not act as a
/// synchronized callback-start cutoff across threads.
fn is_fenced(start: usize, barrier: &AtomicUsize) -> bool {
    start >= barrier.load(Ordering::Relaxed)
}

#[cfg(test)]
std::thread_local! {
    pub(super) static LAST_DRIVE_THREADS: Cell<usize> = const { Cell::new(0) };
}

/// Fold every record in `splits` into per-worker accumulators across at most
/// `threads` workers, returning one accumulator per started worker.
///
/// `splits` delimits the chunks, and is scanned on a thread of its own while
/// the workers parse the chunks it has already found. Workers claim chunks from
/// a shared cursor, so an uneven document balances itself rather than stranding
/// a long chunk on one thread. A worker is started only once there is a chunk
/// for it, so a document of fewer chunks than `threads` starts fewer workers.
///
/// Each worker seeds its accumulator with `init` and folds its records into it
/// with `step`. The returned vector holds one accumulator per started worker in
/// no particular order — a worker that claimed no chunk still contributes its
/// seed — so the caller combines them however its reduction demands. Combined
/// results match a single-pass serial fold when `init` supplies an identity
/// element and the caller's merge is associative and commutative. On failure
/// the accumulators are discarded and the earliest error is returned instead.
pub(super) fn drive<F, T, Init, Step, E>(
    input: &[u8],
    format: FormatOptions,
    options: &ParseOptions,
    splits: &Splits<'_>,
    threads: WorkerCount,
    init: &Init,
    step: &Step,
) -> Result<Vec<T>, E>
where
    F: CsvFormat,
    Init: Fn() -> T + Sync,
    Step: Fn(&mut T, &Record<'_>) -> Result<(), E> + Sync,
    T: Send,
    E: From<Error> + Send,
{
    let cursor = SplitCounter(AtomicUsize::new(0));
    let barrier = SplitCounter(failure_barrier());

    thread::scope(|scope| {
        let scanner = spawn_worker(scope, || splits.scan())?;
        let mut handles = Vec::new();
        let mut refused = None;
        for _ in splits.first_chunks(threads.get()) {
            let spawned = {
                let (cursor, barrier, options) = (&cursor, &barrier, options.clone());
                spawn_worker(scope, move || {
                    worker::<F, T, Init, Step, E>(input, format, options, splits, cursor, barrier, init, step)
                })
            };
            match spawned {
                Ok(handle) => handles.push(handle),
                Err(error) => {
                    // The workers already started then find no further chunk.
                    splits.abandon();
                    refused = Some(error);
                    // #[gamma::skip(loop.break_to_continue, loop.delete_break, tag = "equivalent", reason = "abandon makes every subsequent first_chunks exists probe return false without scanning, so the iterator ends before another spawn or state update")]
                    break;
                }
            }
        }
        #[cfg(test)]
        LAST_DRIVE_THREADS.set(handles.len());

        // The earliest failure by byte offset is the one a serial parse would
        // have reported, so it is the one returned no matter which worker found
        // it.
        let mut accumulators = Vec::with_capacity(handles.len());
        let mut earliest: Option<(usize, E)> = None;
        for handle in handles {
            let (accumulator, failure) = join_worker(handle);
            accumulators.push(accumulator);
            earliest = pick_earlier(earliest, failure);
        }
        join_worker(scanner);
        if let Some(error) = refused {
            return Err(E::from(error));
        }
        match earliest {
            Some((_, error)) => Err(error),
            None => Ok(accumulators),
        }
    })
}

fn failure_is_earlier(candidate: usize, current: Option<usize>) -> bool {
    current.is_none_or(|current| candidate < current)
}

fn pick_earlier<E>(current: Option<(usize, E)>, candidate: Option<(usize, E)>) -> Option<(usize, E)> {
    match (current, candidate) {
        (Some(current), Some(candidate)) if !failure_is_earlier(candidate.0, Some(current.0)) => Some(current),
        (_, Some(candidate)) => Some(candidate),
        (current, None) => current,
    }
}

/// Run `consume` over every record in `splits` across at most `threads`
/// workers.
///
/// This is [`drive`] with the unit accumulator: a closure that keeps no state
/// of its own and reports only whether it accepted each record.
pub(super) fn for_each<F, C, E>(
    input: &[u8],
    format: FormatOptions,
    options: &ParseOptions,
    splits: &Splits<'_>,
    threads: WorkerCount,
    consume: &C,
) -> Result<(), E>
where
    F: CsvFormat,
    C: Fn(&Record<'_>) -> Result<(), E> + Sync,
    E: From<Error> + Send,
{
    let init = || ();
    let step = |(): &mut (), record: &Record<'_>| consume(record);
    drive::<F, (), _, _, E>(input, format, options, splits, threads, &init, &step)?;
    Ok(())
}

/// Claim and parse chunks until they run out or an earlier failure fences them.
///
/// A worker returns its own accumulator and its first failure, if any; the
/// caller reconciles the several workers' failures into the earliest.
#[expect(
    clippy::too_many_arguments,
    reason = "a worker is handed the whole parse context by reference; bundling it would only move the arguments into a struct built at the call site"
)]
fn worker<F, T, Init, Step, E>(
    input: &[u8],
    format: FormatOptions,
    options: ParseOptions,
    splits: &Splits<'_>,
    cursor: &AtomicUsize,
    barrier: &AtomicUsize,
    init: &Init,
    step: &Step,
) -> (T, Option<(usize, E)>)
where
    F: CsvFormat,
    Init: Fn() -> T,
    Step: Fn(&mut T, &Record<'_>) -> Result<(), E>,
    E: From<Error>,
{
    let _stop_siblings = PanicFence(barrier);
    let mut parser = match SliceReader::<F>::build(input, format, options) {
        Ok(parser) => parser,
        // The configuration was already validated once on the calling thread,
        // so this arm does not run today. If it ever does, its offset of 0 wins
        // the earliest-failure comparison, so this error replaces any parse
        // error that another worker reports.
        Err(error) => return (init(), Some((0, E::from(error)))),
    };

    let mut accumulator = init();
    loop {
        // gamma::skip(literal.int_decrement, reason = "a zero increment repeatedly claims the same chunk and exceeded the two-minute timeout")
        // #[gamma::skip(literal.int_decrement, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
        let index = cursor.fetch_add(1, Ordering::Relaxed);
        let Some((start, end)) = splits.chunk(index) else {
            return (accumulator, None);
        };
        if is_fenced(start.byte, barrier) {
            return (accumulator, None);
        }
        let end = end.map_or(ChunkEnd::Document(input), ChunkEnd::Boundary);

        if let Some(failure) = parse_chunk::<F, T, Step, E>(&mut parser, start, end, barrier, &mut accumulator, step) {
            fence(barrier, failure.0);
            return (accumulator, Some(failure));
        }
    }
}

/// Parse the records in `[start, end)`, folding each borrowed one into `acc`.
///
/// Returns the byte offset and error of the first failure — a seek that could
/// not land, a malformed record, or the closure's own refusal — or `None` once
/// the chunk is exhausted.
fn parse_chunk<F, T, Step, E>(
    parser: &mut SliceReader<'_, F>,
    start: Boundary,
    end: ChunkEnd<'_>,
    barrier: &AtomicUsize,
    acc: &mut T,
    step: &Step,
) -> Option<(usize, E)>
where
    F: CsvFormat,
    Step: Fn(&mut T, &Record<'_>) -> Result<(), E>,
    E: From<Error>,
{
    if let Err(error) = parser.seek(start.into()) {
        return Some((start.byte, E::from(error)));
    }

    let locate_error = |error: Error| (error.location().byte, E::from(error));
    loop {
        let outcome = (|| {
            // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "Successful seek has settled headers and cleared failures; every yielded line is immediately materialized and every materialization error exits, so next_line only positions a fresh record and cannot fail in this loop")]
            let Some(mut line) = parser.next_line().map_err(locate_error)? else {
                return Ok(ControlFlow::Break(()));
            };
            let record = line.record().map_err(locate_error)?;
            // The terminator belongs to this record, not the next chunk.
            let range = record.byte_range();
            // Relaxed pre-call check: skips `step` once an earlier fence is
            // visible here, without synchronizing with concurrent fence updates.
            if is_fenced(range.start, barrier) {
                return Ok(ControlFlow::Break(()));
            }
            step(acc, &record).map_err(|error| (range.start, error))?;
            if end.reached(range.end) {
                Ok(ControlFlow::Break(()))
            } else {
                Ok(ControlFlow::Continue(()))
            }
        })();
        match outcome {
            Ok(ControlFlow::Continue(())) => {}
            Ok(ControlFlow::Break(())) => return None,
            Err(failure) => return Some(failure),
        }
    }
}

/// Lower the barrier to `offset` if it names an earlier failure than is known.
pub(crate) fn fence(barrier: &AtomicUsize, offset: usize) {
    // gamma::skip(expr.decrement, reason = "lowering the fence by one admitted an unbounded worker loop and exceeded the two-minute timeout")
    barrier.fetch_min(offset, Ordering::Relaxed);
}

/// Lowers the failure fence to byte 0 if its worker unwinds.
///
/// A panic stops a serial parse at once, so a panicking worker lowers the
/// relaxed barrier to byte 0 rather than leaving sibling workers to keep
/// processing the rest of the document while the panic waits for the join.
/// Sibling callbacks whose pre-call check observes the lowered fence are
/// skipped; a callback that already passed its check may still start or finish.
pub(crate) struct PanicFence<'barrier>(pub(crate) &'barrier AtomicUsize);

impl Drop for PanicFence<'_> {
    fn drop(&mut self) {
        if thread::panicking() {
            fence(self.0, 0);
        }
    }
}

#[cfg(test)]
mod tests {
    use core::num::NonZeroUsize;
    use core::sync::atomic::{AtomicUsize, Ordering};
    use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
    use std::sync::{Condvar, Mutex, mpsc};
    use std::time::Duration;
    use std::{io, thread};

    use super::{
        Boundary, ChunkEnd, LAST_DRIVE_THREADS, NO_FAILURE, Splits, WorkerCount, drive, failure_barrier, failure_is_earlier, fence,
        is_fenced, parse_chunk, pick_earlier, worker,
    };
    use crate::config::{FormatOptions, Headers, ParseOptions};
    use crate::format::Csv;
    use crate::parallel::{INJECT_SPAWN_PANIC, InjectedPanic, SPAWNS_BEFORE_REFUSAL};
    use crate::stream::adapters::SliceReader;
    use crate::{Error, ErrorKind, Location, Record};

    #[test]
    fn refusing_a_worker_cancels_even_already_published_chunks() {
        let input = b"a\nb\n";
        let chunks = [Boundary {
            byte: 0,
            line: 1,
            record: 0,
        }];
        let splits = Splits::from_boundaries(input, &chunks);
        SPAWNS_BEFORE_REFUSAL.set(Some(1));
        let result = drive::<Csv, _, _, _, Error>(
            input,
            FormatOptions::CSV,
            &ParseOptions::new().headers(Headers::None),
            &splits,
            WorkerCount::requested(NonZeroUsize::new(1).unwrap()),
            &|| (),
            &|(), _| Ok(()),
        );
        SPAWNS_BEFORE_REFUSAL.set(None);
        assert_eq!(result.unwrap_err().kind(), ErrorKind::Io(io::ErrorKind::WouldBlock));
        assert!(splits.chunk(0).is_none());
    }

    #[test]
    fn unordered_scanner_panics_preserve_the_original_payload_when_joined() {
        for refusal in [None, Some(1)] {
            let input = b"a\nb\n";
            let chunks = [Boundary {
                byte: 0,
                line: 1,
                record: 0,
            }];
            let splits = Splits::from_boundaries(input, &chunks);
            INJECT_SPAWN_PANIC.set(true);
            SPAWNS_BEFORE_REFUSAL.set(refusal);
            let panic = catch_unwind(AssertUnwindSafe(|| {
                drive::<Csv, _, _, _, Error>(
                    input,
                    FormatOptions::CSV,
                    &ParseOptions::new().headers(Headers::None),
                    &splits,
                    WorkerCount::requested(NonZeroUsize::new(1).unwrap()),
                    &|| (),
                    &|(), _| Ok(()),
                )
            }));
            INJECT_SPAWN_PANIC.set(false);
            SPAWNS_BEFORE_REFUSAL.set(None);
            assert!(panic.unwrap_err().downcast_ref::<InjectedPanic>().is_some());
        }
    }

    #[test]
    fn panic_fences_cover_byte_zero_but_normal_drops_preserve_the_barrier() {
        let barrier = failure_barrier();
        {
            let _guard = super::PanicFence(&barrier);
        }
        assert_eq!(barrier.load(Ordering::Relaxed), NO_FAILURE);
        let unwound = catch_unwind(|| {
            let _guard = super::PanicFence(&barrier);
            resume_unwind(Box::new(()));
        });
        unwound.expect_err("the unwind must escape the guarded operation");
        assert_eq!(barrier.load(Ordering::Relaxed), 0);
        assert!(is_fenced(0, &barrier));
    }

    #[test]
    fn shared_worker_callbacks_cover_refusal_fences_and_parser_failures() {
        let init: fn() -> usize = || 0;
        let step: fn(&mut usize, &Record<'_>) -> Result<(), Error> = |count, record| {
            if record.get(0) == Some(b"refuse".as_slice()) {
                return Err(Error::detailed(ErrorKind::Decode, "consumer refusal"));
            }
            *count += 1;
            Ok(())
        };
        let options = ParseOptions::new().headers(Headers::None);
        let start = Boundary {
            byte: 0,
            line: 1,
            record: 0,
        };
        let chunks = [start];
        for (input, failure) in [
            (b"a\nb\n".as_slice(), None),
            (b"a\nrefuse\n", Some(ErrorKind::Decode)),
            (b"a\n\"bad\"q\n", Some(ErrorKind::UnexpectedByteAfterQuote(b'q'))),
        ] {
            for allowed in [None, Some(0), Some(1)] {
                let splits = Splits::from_boundaries(input, &chunks);
                SPAWNS_BEFORE_REFUSAL.set(allowed);
                let result = drive::<Csv, _, _, _, Error>(
                    input,
                    FormatOptions::CSV,
                    &options,
                    &splits,
                    WorkerCount::requested(NonZeroUsize::new(1).unwrap()),
                    &init,
                    &step,
                );
                SPAWNS_BEFORE_REFUSAL.set(None);
                if allowed.is_some() {
                    assert_eq!(result.unwrap_err().kind(), ErrorKind::Io(io::ErrorKind::WouldBlock));
                } else if let Some(kind) = failure {
                    assert_eq!(result.unwrap_err().kind(), kind);
                } else {
                    assert_eq!(result.unwrap().into_iter().sum::<usize>(), 2);
                }
            }
        }
        let input = b"a\nb\n";
        let splits = Splits::from_boundaries(input, &chunks);
        let (count, failure) = worker::<Csv, _, _, _, Error>(
            input,
            FormatOptions::CSV.delimiter(b'"'),
            options.clone(),
            &splits,
            &AtomicUsize::new(0),
            &failure_barrier(),
            &init,
            &step,
        );
        assert_eq!(count, 0);
        let (offset, error) = failure.unwrap();
        assert_eq!(offset, 0);
        assert_eq!(error.kind(), ErrorKind::Configuration);
        for (byte, fenced, expected) in [(100, false, 0), (0, true, 0), (0, false, 2)] {
            let mut parser = SliceReader::<Csv>::new(input, options.clone()).unwrap();
            let mut count = 0;
            let failure = parse_chunk::<Csv, _, _, Error>(
                &mut parser,
                Boundary { byte, ..start },
                ChunkEnd::Boundary(input.len() + 1),
                &AtomicUsize::new(if fenced { 0 } else { NO_FAILURE }),
                &mut count,
                &step,
            );
            assert_eq!(count, expected);
            assert_eq!(failure.is_some(), byte == 100);
            if fenced {
                assert_eq!(parser.location().byte, b"a\n".len());
            }
        }
        let mut parser = SliceReader::<Csv>::new(b"too long\n", options.limits(crate::config::Limits::new(4, 100, 10))).unwrap();
        let failure = parse_chunk::<Csv, _, _, Error>(
            &mut parser,
            start,
            ChunkEnd::Document(b"too long\n"),
            &failure_barrier(),
            &mut 0,
            &step,
        )
        .unwrap();
        assert_eq!(failure.1.kind(), ErrorKind::RecordTooLarge { limit: 4 });
    }

    #[test]
    fn an_already_running_later_chunk_stops_before_its_next_callback() {
        let input = b"early\nlater-1\nlater-2\n";
        let options = ParseOptions::new().headers(Headers::None);
        let mut parser = SliceReader::<Csv>::new(input, options).expect("a valid test document");
        let barrier = AtomicUsize::new(NO_FAILURE);
        let callbacks = AtomicUsize::new(0);
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();

        thread::scope(|scope| {
            let worker = {
                let (barrier, callbacks) = (&barrier, &callbacks);
                scope.spawn(move || {
                    // Keep the sole sender inside the worker so an early return
                    // or unwind disconnects `entered_rx` instead of blocking
                    // the test.
                    let step = |(): &mut (), _record: &Record<'_>| {
                        if callbacks.fetch_add(1, Ordering::Relaxed) == 0 {
                            let _ = entered_tx.send(());
                            release_rx
                                .recv_timeout(Duration::from_secs(10))
                                .expect("the main thread releases the running callback");
                        }
                        Ok::<(), Error>(())
                    };
                    parse_chunk::<Csv, (), _, Error>(
                        &mut parser,
                        Boundary {
                            byte: 6,
                            line: 2,
                            record: 1,
                        },
                        ChunkEnd::Document(input),
                        barrier,
                        &mut (),
                        &step,
                    )
                })
            };

            let entered = entered_rx.recv_timeout(Duration::from_secs(10));
            fence(&barrier, 0);
            let _ = release_tx.send(());

            let outcome = worker.join().expect("the worker did not panic");
            entered.expect("the worker entered the first callback");
            assert!(outcome.is_none());
        });

        assert_eq!(
            callbacks.load(Ordering::Relaxed),
            1,
            "the callback that was already running may finish, but no later callback may begin"
        );
    }

    #[test]
    fn a_later_chunk_runs_its_callback_before_an_earlier_failure_is_found() {
        let input = b"a\n\"b\"x\nc\n";
        let options = ParseOptions::new().headers(Headers::None);
        let mut serial = SliceReader::<Csv>::new(input, options.clone()).expect("a valid test document");
        let want = loop {
            let mut line = serial
                .next_line()
                .expect("the records are framed")
                .expect("the malformed record is reached");
            if let Err(error) = line.record() {
                break error;
            }
        };

        let chunks = [
            Boundary {
                byte: 0,
                line: 1,
                record: 0,
            },
            Boundary {
                byte: 7,
                line: 3,
                record: 2,
            },
        ];
        let latest = AtomicUsize::new(0);
        let gate = (Mutex::new(false), Condvar::new());
        let failure = super::for_each::<Csv, _, Error>(
            input,
            FormatOptions::CSV,
            &options,
            &Splits::from_boundaries(input, &chunks),
            WorkerCount::requested(NonZeroUsize::new(2).expect("two is non-zero")),
            &|record| {
                let start = record.byte_range().start;
                latest.fetch_max(start, Ordering::Relaxed);
                let (opened, changed) = &gate;
                let opened = opened.lock().expect("the gate is not poisoned");
                if start == 0 {
                    // Hold the first chunk short of its failure until the
                    // second chunk's worker has run its callback.
                    let (opened, _) = changed
                        .wait_timeout_while(opened, Duration::from_mins(1), |opened| !*opened)
                        .expect("the gate is not poisoned");
                    assert!(*opened, "the second chunk's callback never ran");
                } else {
                    let mut opened = opened;
                    *opened = true;
                    changed.notify_all();
                }
                Ok(())
            },
        )
        .expect_err("the second record is malformed");

        assert_eq!(failure.location(), want.location());
        assert!(
            latest.load(Ordering::Relaxed) > failure.location().byte,
            "a callback ran for a record past the reported failure"
        );
    }

    #[test]
    fn failure_order_is_exact() {
        assert_eq!(NO_FAILURE, usize::MAX);
        let barrier = failure_barrier();
        assert_eq!(barrier.load(Ordering::Relaxed), usize::MAX);
        assert!(!is_fenced(usize::MAX - 1, &barrier));
        assert!(is_fenced(usize::MAX, &barrier));
        fence(&barrier, 4);
        assert!(!is_fenced(3, &barrier));
        assert!(is_fenced(4, &barrier));
        assert!(failure_is_earlier(4, None));
        assert!(failure_is_earlier(4, Some(5)));
        assert!(!failure_is_earlier(4, Some(4)));
        assert!(!failure_is_earlier(5, Some(4)));
        assert_eq!(pick_earlier::<u8>(None, None), None);
        assert_eq!(pick_earlier(None, Some((4, 1))), Some((4, 1)));
        assert_eq!(pick_earlier(Some((4, 1)), None), Some((4, 1)));
        assert_eq!(pick_earlier(Some((5, 1)), Some((4, 2))), Some((4, 2)));
        assert_eq!(pick_earlier(Some((4, 1)), Some((5, 2))), Some((4, 1)));
        assert_eq!(pick_earlier(Some((4, 1)), Some((4, 2))), Some((4, 1)));
    }

    #[test]
    fn successful_two_chunk_parse_uses_requested_workers() {
        let options = ParseOptions::new().headers(Headers::None);
        let chunks = [
            Boundary {
                byte: 0,
                line: 1,
                record: 0,
            },
            Boundary {
                byte: 2,
                line: 2,
                record: 1,
            },
        ];
        super::for_each::<Csv, _, Error>(
            b"a\nb\n",
            FormatOptions::CSV,
            &options,
            &Splits::from_boundaries(b"a\nb\n", &chunks),
            WorkerCount::requested(NonZeroUsize::new(2).expect("two is non-zero")),
            &|_| Ok(()),
        )
        .expect("the records parse");
        assert_eq!(LAST_DRIVE_THREADS.get(), 2);
    }

    #[test]
    fn barriers_stop_equal_offsets_and_worker_failures_lower_the_fence() {
        let input = b"a\nb\n";
        let options = ParseOptions::new().headers(Headers::None);
        let chunks = [Boundary {
            byte: 0,
            line: 1,
            record: 0,
        }];

        let cursor = AtomicUsize::new(0);
        let barrier = AtomicUsize::new(0);
        let callbacks = AtomicUsize::new(0);
        let ((), failure) = worker::<Csv, (), _, _, Error>(
            input,
            FormatOptions::CSV,
            options.clone(),
            &Splits::from_boundaries(input, &chunks),
            &cursor,
            &barrier,
            &|| (),
            &|(), _| {
                callbacks.fetch_add(1, Ordering::Relaxed);
                Ok(())
            },
        );
        assert!(failure.is_none());
        assert_eq!(callbacks.load(Ordering::Relaxed), 0);

        let mut parser = SliceReader::<Csv>::new(input, options.clone()).expect("the parser builds");
        let callbacks = AtomicUsize::new(0);
        let failure = parse_chunk::<Csv, (), _, Error>(&mut parser, chunks[0], ChunkEnd::Document(input), &barrier, &mut (), &|(), _| {
            callbacks.fetch_add(1, Ordering::Relaxed);
            Ok(())
        });
        assert!(failure.is_none());
        assert_eq!(callbacks.load(Ordering::Relaxed), 0);

        let cursor = AtomicUsize::new(0);
        let barrier = AtomicUsize::new(NO_FAILURE);
        let ((), failure) = worker::<Csv, (), _, _, Error>(
            input,
            FormatOptions::CSV,
            options,
            &Splits::from_boundaries(input, &chunks),
            &cursor,
            &barrier,
            &|| (),
            &|(), _| Err(Error::detailed(ErrorKind::Configuration, "stop")),
        );
        assert_eq!(failure.as_ref().map(|failure| failure.0), Some(0));
        assert_eq!(barrier.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn parse_chunk_seek_and_parse_errors() {
        let input = b"valid\n\"bad\"quote\n";
        let options = ParseOptions::new().headers(Headers::None);
        let mut parser = SliceReader::<Csv>::new(input, options).expect("valid");
        let barrier = AtomicUsize::new(NO_FAILURE);

        // Seek past end of input
        let res = parse_chunk::<Csv, (), _, Error>(
            &mut parser,
            Boundary {
                byte: 1000,
                line: 10,
                record: 5,
            },
            ChunkEnd::Document(input),
            &barrier,
            &mut (),
            &|_acc, _rec| Ok(()),
        );
        let (offset, error) = res.expect("seeking past the end fails");
        assert_eq!(offset, 1000);
        assert_eq!(error.kind(), ErrorKind::Configuration);

        // Parse error in chunk (line.record error)
        let res = parse_chunk::<Csv, (), _, Error>(
            &mut parser,
            Boundary {
                byte: 6,
                line: 2,
                record: 1,
            },
            ChunkEnd::Document(input),
            &barrier,
            &mut (),
            &|_acc, _rec| Ok(()),
        );
        // A parse failure is placed at the byte the parser rejected.
        let (offset, error) = res.expect("the malformed record fails");
        assert_eq!(offset, 11);
        assert_eq!(error.kind(), ErrorKind::UnexpectedByteAfterQuote(b'q'));
        assert_eq!(error.location().record, 1);

        // next_line error in parse_chunk
        let opts_limit = ParseOptions::new()
            .headers(Headers::None)
            .limits(crate::config::Limits::new(4, 100, 10));
        let mut p_limit = SliceReader::<Csv>::new(b"toolong_record\n", opts_limit).expect("valid parser");
        let res_nl = parse_chunk::<Csv, (), _, Error>(
            &mut p_limit,
            Boundary {
                byte: 0,
                line: 1,
                record: 0,
            },
            ChunkEnd::Document(b"toolong_record\n"),
            &barrier,
            &mut (),
            &|_acc, _rec| Ok(()),
        );
        let (offset, error) = res_nl.expect("the oversized record fails");
        assert_eq!(offset, 5);
        assert_eq!(error.kind(), ErrorKind::RecordTooLarge { limit: 4 });

        // fence updates
        let b = AtomicUsize::new(NO_FAILURE);
        fence(&b, 100);
        assert_eq!(b.load(Ordering::Relaxed), 100);
        fence(&b, 50);
        assert_eq!(b.load(Ordering::Relaxed), 50);
        fence(&b, 200); // larger than current, no change
        assert_eq!(b.load(Ordering::Relaxed), 50);

        // step returning error
        let res_step_err = parse_chunk::<Csv, (), _, Error>(
            &mut parser,
            Boundary {
                byte: 0,
                line: 1,
                record: 0,
            },
            ChunkEnd::Document(input),
            &barrier,
            &mut (),
            &|_acc, _rec| Err(Error::detailed(ErrorKind::Decode, "step fail")),
        );
        let (offset, error) = res_step_err.expect("the step error stops the chunk");
        assert_eq!(offset, 0);
        assert_eq!(error.kind(), ErrorKind::Decode);
    }

    #[test]
    #[expect(clippy::too_many_lines, reason = "the test checks error barriers at each worker chunk boundary")]
    fn test_worker_skips_chunks_after_barrier() {
        let input = b"valid\n\"bad\"quote\nvalid3\nvalid4\n";
        let options = ParseOptions::new().headers(Headers::None);
        let chunks = vec![
            Boundary {
                byte: 0,
                line: 1,
                record: 0,
            },
            Boundary {
                byte: 6,
                line: 2,
                record: 1,
            },
            Boundary {
                byte: 17,
                line: 3,
                record: 2,
            },
            Boundary {
                byte: 24,
                line: 4,
                record: 3,
            },
        ];
        let res = drive::<Csv, usize, _, _, Error>(
            input,
            FormatOptions::CSV,
            &options,
            &Splits::from_boundaries(input, &chunks),
            WorkerCount::requested(NonZeroUsize::new(2).expect("two is non-zero")),
            &|| 0,
            &|_acc, _rec| Ok(()),
        );
        let error = res.unwrap_err();
        assert_eq!(error.kind(), ErrorKind::UnexpectedByteAfterQuote(b'q'));
        assert_eq!(
            error.location(),
            Location {
                byte: 11,
                line: 2,
                record: 1,
                field: 0
            }
        );

        // A published failure fences later work regardless of worker scheduling:
        // the worker stops after claiming the first fenced chunk without parsing
        // it or claiming subsequent chunks.
        let fenced_input = b"valid\nvalid2\n\"bad\"quote\nvalid4\n";
        let fenced_chunks = vec![
            Boundary {
                byte: 0,
                line: 1,
                record: 0,
            },
            Boundary {
                byte: 6,
                line: 2,
                record: 1,
            },
            Boundary {
                byte: 13,
                line: 3,
                record: 2,
            },
            Boundary {
                byte: 24,
                line: 4,
                record: 3,
            },
        ];
        let cursor = AtomicUsize::new(2);
        let barrier = AtomicUsize::new(6);
        let (seen, failure) = worker::<Csv, usize, _, _, Error>(
            fenced_input,
            FormatOptions::CSV,
            options.clone(),
            &Splits::from_boundaries(fenced_input, &fenced_chunks),
            &cursor,
            &barrier,
            &|| 0,
            &|seen, _| {
                *seen += 1;
                Ok(())
            },
        );
        assert_eq!(seen, 0);
        assert!(failure.is_none());
        assert_eq!(cursor.into_inner(), 3);

        // for_each test
        let count = AtomicUsize::new(0);
        let res_fe = super::for_each::<Csv, _, Error>(
            b"a\nb\n",
            FormatOptions::CSV,
            &options,
            &Splits::from_boundaries(
                b"a\nb\n",
                &[
                    Boundary {
                        byte: 0,
                        line: 1,
                        record: 0,
                    },
                    Boundary {
                        byte: 2,
                        line: 2,
                        record: 1,
                    },
                ],
            ),
            WorkerCount::requested(NonZeroUsize::new(2).expect("two is non-zero")),
            &|_rec| {
                count.fetch_add(1, Ordering::Relaxed);
                Ok(())
            },
        );
        res_fe.unwrap();
        assert_eq!(count.into_inner(), 2);

        // Test worker with invalid format options to hit SliceReader::build error in worker
        let invalid_opts = FormatOptions::CSV.delimiter(b'"');
        let cursor = AtomicUsize::new(0);
        let barrier = AtomicUsize::new(NO_FAILURE);
        let ((), err) = worker::<Csv, (), _, _, Error>(
            input,
            invalid_opts,
            options,
            &Splits::from_boundaries(input, &chunks),
            &cursor,
            &barrier,
            &|| (),
            &|_acc, _rec| Ok(()),
        );
        assert_eq!(err.as_ref().map(|error| error.0), Some(0));
    }
}
