// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#[cfg(test)]
use core::convert::Infallible;
use core::iter;
use core::num::NonZeroUsize;
use core::ops::{ControlFlow, Range};
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, OnceLock, PoisonError};
use std::thread;

use coseva_unsafe::quote_scan;

use crate::config::Dialect;
use crate::error::Location;

/// A record boundary, carrying everything a parser needs to resume there.
///
/// The line and record counters are what let a worker report absolute
/// positions: it seeks to `byte` with these counters restored, so the offsets,
/// physical lines and record indices it reports are the ones a serial parse of
/// the whole document would have reported.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Boundary {
    pub(crate) byte: usize,
    pub(crate) line: u64,
    pub(crate) record: u64,
}

impl From<Location> for Boundary {
    fn from(location: Location) -> Self {
        Self {
            byte: location.byte,
            line: location.line,
            record: location.record,
        }
    }
}

impl From<Boundary> for Location {
    fn from(boundary: Boundary) -> Self {
        Self {
            byte: boundary.byte,
            line: boundary.line,
            record: boundary.record,
            field: 0,
        }
    }
}

/// The record boundaries that split an input into chunks, published in order
/// as a scan finds them, so the chunks can be parsed while the scan is still
/// running.
///
/// The boundaries cut the input from a given start into at most a requested
/// number of chunks of about equal size, consecutive boundaries delimiting one
/// chunk each. They land only at true record starts: a boundary is the first
/// record start at or after a fixed target, and the scan knows exactly which
/// record endings lie inside quoted fields.
///
/// The scan divides among the threads. The input is cut into one segment per
/// target, and [`Self::scan`] and every reader waiting in [`Self::chunk`] or
/// [`Self::exists`] claim segments in order and summarize them, each as though
/// it began outside quotes. Folding the summaries in order recovers each
/// segment's true quote state, line and record, and with them the boundaries,
/// which are published as soon as the segments before them are folded. So the
/// front of the input is parsed while the back is still being summarized, and
/// a reader that would otherwise wait does scan work instead.
pub(crate) struct Splits<'input> {
    input: &'input [u8],
    dialect: Dialect,
    segments: Segments,
    /// One slot for each boundary the scan can find, the first holding the
    /// start, and for each segment.
    slots: Box<[Slot]>,
    /// The published boundary count in the high bits and a waiter flag in bit 0.
    published: SplitCounter,
    /// The next segment to claim.
    claimed: SplitCounter,
    /// The summaries folded so far, advanced by whichever thread completes the
    /// next one due.
    fold: Mutex<Fold>,
    /// The record number the input ends at, set once the scan has finished.
    end: OnceLock<u64>,
    /// Set once no reader wants any more chunks.
    abandoned: AtomicBool,
    /// How many readers are blocked until the scan makes progress.
    waiting: Mutex<usize>,
    progressed: Condvar,
    #[cfg(test)]
    work: SplitWork,
}

#[cfg(test)]
#[derive(Default)]
struct SplitWork {
    wake_locks: AtomicUsize,
    notifications: AtomicUsize,
    registrations: AtomicUsize,
    deregistrations: AtomicUsize,
    wait_observer: OnceLock<std::sync::mpsc::Sender<usize>>,
}

#[derive(Debug)]
#[repr(align(64))]
pub(super) struct SplitCounter(pub(super) AtomicUsize);

impl core::ops::Deref for SplitCounter {
    type Target = AtomicUsize;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<'input> Splits<'input> {
    /// Prepare to split `input` from `start` into up to `wanted` chunks.
    ///
    /// Only `start` is known until the segments are summarized.
    pub(crate) fn new(input: &'input [u8], dialect: Dialect, start: Boundary, wanted: usize) -> Self {
        let segments = Segments::new(input.len(), start.byte, wanted);
        // Each boundary after the start is due at a distinct target inside the
        // input, one per segment after the first, so there are no more of them
        // than chunks wanted or bytes to split. A caller asking for more chunks
        // than that, as a huge thread count does, reserves no more.
        let slots = segments.count.max(1);
        Self {
            input,
            dialect,
            segments,
            slots: iter::once(Slot::from(start))
                .chain(iter::repeat_with(Slot::default))
                .take(slots)
                .collect(),
            published: SplitCounter(AtomicUsize::new(2)),
            // #[gamma::skip(literal.int_increment, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
            claimed: SplitCounter(AtomicUsize::new(0)),
            fold: Mutex::new(Fold::new(start)),
            // With nothing to split, the end is known without a scan.
            // #[gamma::skip(cond.always_false, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
            end: if segments.count == 0 {
                OnceLock::from(start.record)
            } else {
                OnceLock::new()
            },
            abandoned: AtomicBool::new(false),
            waiting: Mutex::new(0),
            progressed: Condvar::new(),
            #[cfg(test)]
            work: SplitWork::default(),
        }
    }

    /// The chunks `boundaries` delimit, as though a scan had found them.
    #[cfg(test)]
    pub(crate) fn from_boundaries(input: &'input [u8], boundaries: &[Boundary]) -> Self {
        let start = boundaries[0];
        Self {
            input,
            dialect: Dialect::CSV,
            segments: Segments::new(0, 0, 0),
            slots: boundaries.iter().copied().map(Slot::from).collect(),
            published: SplitCounter(AtomicUsize::new(boundaries.len() << 1)),
            claimed: SplitCounter(AtomicUsize::new(0)),
            fold: Mutex::new(Fold::new(start)),
            end: OnceLock::from(boundaries[boundaries.len() - 1].record),
            abandoned: AtomicBool::new(false),
            waiting: Mutex::new(0),
            progressed: Condvar::new(),
            work: SplitWork::default(),
        }
    }

    /// Summarize segments until none is left to claim, and finish the scan if
    /// every segment is folded.
    ///
    /// A scan already finished does nothing, and one abandoned stops at its
    /// next segment. Should a summary panic, the readers are released as
    /// though the scan had been abandoned rather than left waiting. Any number
    /// of threads may scan at once.
    pub(crate) fn scan(&self) {
        // #[gamma::skip(cond.negate, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
        while self.help() {}
        self.advance();
    }

    /// Tell every reader there are no more chunks, and stop the scan at its
    /// next segment.
    // #[gamma::skip(fn_value.unit, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
    pub(crate) fn abandon(&self) {
        // #[gamma::skip(literal.bool_flip, stmt.delete_call, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
        self.abandoned.store(true, Ordering::Release);
        // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
        self.wake();
    }

    /// The chunk at `index`: the boundary it begins at and, unless it runs to
    /// the end of the input, the byte the next one begins at.
    ///
    /// Waits until the scan has found both, summarizing segments meanwhile.
    /// `None` for an index past the last chunk, and for every index once the
    /// scan is abandoned.
    // #[gamma::skip(parameter.default_shadow, reason = "interrupted campaign: timeout or out of memory")]
    pub(crate) fn chunk(&self, index: usize) -> Option<(Boundary, Option<usize>)> {
        let published = self.wait_for(index.saturating_add(2));
        if index >= published {
            return None;
        }
        let end = if index + 1 < published {
            Some(
                // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "index + 1 is below the acquired publication count, and publication stores each immutable boundary before incrementing that count; this slot is therefore always Some")]
                self.slot(index + 1)?.byte,
            )
        } else {
            None
        };
        Some((
            // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "index is below the acquired publication count, and publication stores each immutable boundary before incrementing that count; this slot is therefore always Some")]
            self.slot(index)?,
            end,
        ))
    }

    /// The indices below `limit`, each once its chunk is found, ending at the
    /// first chunk the scan does not find.
    ///
    /// Spawning a worker for each keeps a document with fewer chunks than
    /// threads from starting threads that would find no work.
    pub(crate) fn first_chunks(&self, limit: usize) -> impl Iterator<Item = usize> + '_ {
        (0..limit).take_while(|&index| self.exists(index))
    }

    /// Whether there is a chunk at `index`, waiting until the scan has found
    /// where it begins or that it does not.
    pub(crate) fn exists(&self, index: usize) -> bool {
        self.wait_for(index.saturating_add(1)) > index
    }

    /// How many chunks the scan has found so far.
    #[cfg(any(test, any(test, feature = "benchmarking")))]
    pub(crate) fn chunk_count(&self) -> usize {
        self.published.load(Ordering::Acquire) >> 1
    }

    /// The most chunks the scan can find.
    pub(crate) fn most_chunks(&self) -> usize {
        self.slots.len()
    }

    /// The boundary the first chunk begins at.
    #[cfg(any(test, feature = "index"))]
    pub(crate) fn start(&self) -> Boundary {
        self.slot(0).expect("the first slot holds the start from construction")
    }

    /// How far the scan has numbered the input: the byte offset and record
    /// number of the last boundary it published, or of the input's end once it
    /// has finished.
    #[cfg(any(test, any(test, feature = "index"), any(test, feature = "benchmarking")))]
    pub(crate) fn reached(&self) -> (usize, u64) {
        if let Some(&end) = self.end.get() {
            return (self.input.len(), end);
        }
        let last = (self.published.load(Ordering::Acquire) >> 1).saturating_sub(1);
        let boundary = self.slot(last).expect("every published slot holds its boundary");
        (boundary.byte, boundary.record)
    }

    /// Claim the next segment and summarize it, or say there is none left.
    // #[gamma::skip(fn_value.bool_false, fn_value.bool_true, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
    fn help(&self) -> bool {
        let Some(segment) = self.claim() else {
            // #[gamma::skip(literal.bool_flip, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
            return false;
        };
        self.summarize_claimed(segment);
        // #[gamma::skip(literal.bool_flip, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
        true
    }

    fn summarize_claimed(&self, segment: usize) {
        let _release = AbandonOnUnwind(self);
        let summary = summarize(self.input, self.dialect, self.segments.range(segment));
        // #[gamma::skip(cond.always_false, cond.always_true, cond.negate, result.is_ok_to_is_err, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
        assert!(
            self.slots[segment].summary.set(summary).is_ok(),
            "atomic claims assign each segment to exactly one summarizer"
        );
        // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
        self.advance();
    }

    // #[gamma::skip(fn_value.none, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
    fn claim(&self) -> Option<usize> {
        // #[gamma::skip(cond.always_true, cond.negate, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
        if self.abandoned.load(Ordering::Relaxed)
            // #[gamma::skip(relational.ge_to_le, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
            || self.claimed.load(Ordering::Relaxed) >= self.segments.count
        {
            // #[gamma::skip(option.none_to_some, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
            return None;
        }
        // #[gamma::skip(literal.int_decrement, literal.int_increment, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
        let segment = self.claimed.fetch_add(1, Ordering::Relaxed);
        // #[gamma::skip(relational.lt_to_gt, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
        (segment < self.segments.count).then_some(segment)
    }

    /// Fold every summary that is due, publishing the boundaries it settles,
    /// and finish once the last is folded.
    // #[gamma::skip(fn_value.unit, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
    fn advance(&self) {
        let mut fold = self.fold.lock().unwrap_or_else(PoisonError::into_inner);
        // #[gamma::skip(cond.always_true, cond.negate, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
        if self.abandoned.load(Ordering::Relaxed) {
            return;
        }
        while let Some(summary) = self.slots.get(fold.next).and_then(|slot| slot.summary.get()) {
            let folded = fold.segment(summary, self.input.len(), |boundary| self.publish(boundary));
            // #[gamma::skip(cond.always_true, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
            if folded.is_break() {
                return;
            }
        }
        // #[gamma::skip(cond.always_false, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
        if fold.next == self.segments.count {
            // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
            self.finish(fold.end(self.input, self.dialect, self.segments));
        }
    }

    // #[gamma::skip(fn_value.break_default, reason = "interrupted campaign: timeout or out of memory")]
    fn publish(&self, boundary: Boundary) -> ControlFlow<()> {
        if self.abandoned.load(Ordering::Relaxed) {
            return ControlFlow::Break(());
        }
        let published = self.published.load(Ordering::Relaxed) >> 1;
        // #[gamma::skip(logical.and_to_or, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
        if self.slots.get(published).is_some_and(|slot| slot.boundary.set(boundary).is_ok())
            && self.published.fetch_add(2, Ordering::AcqRel) & 1 != 0
        {
            self.wake();
        }
        // #[gamma::skip(control_flow.continue_to_break, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
        ControlFlow::Continue(())
    }

    // #[gamma::skip(fn_value.unit, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
    fn finish(&self, end: u64) {
        // #[gamma::skip(cond.always_false, cond.always_true, cond.negate, result.is_ok_to_is_err, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
        if self.end.set(end).is_ok() {
            // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
            self.wake();
        }
    }

    // #[gamma::skip(fn_value.bool_false, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
    fn is_finished(&self) -> bool {
        // #[gamma::skip(bool_expr.negate, option.is_some_to_is_none, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
        self.end.get().is_some()
    }

    fn slot(&self, index: usize) -> Option<Boundary> {
        self.slots.get(index)?.boundary.get().copied()
    }

    // #[gamma::skip(fn_value.unit, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
    fn wake(&self) {
        // A reader checks for progress and starts to wait under this lock, so
        // progress made before it is taken is never missed.
        let waiting = self.waiting.lock().unwrap_or_else(PoisonError::into_inner);
        #[cfg(test)]
        self.work.wake_locks.fetch_add(1, Ordering::Relaxed);
        // #[gamma::skip(cond.always_false, cond.negate, literal.int_increment, relational.gt_to_lt, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
        if *waiting > 0 {
            #[cfg(test)]
            self.work.notifications.fetch_add(1, Ordering::Relaxed);
            // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
            self.progressed.notify_all();
        }
    }

    /// How many boundaries are published once at least `count` are or the
    /// scan has stopped, summarizing segments until none is left to claim and
    /// then waiting for whichever comes first.
    fn wait_for(&self, count: usize) -> usize {
        #[cfg(test)]
        let mut remaining_attempts = self.segments.count.saturating_add(1);
        loop {
            #[cfg(test)]
            {
                assert!(remaining_attempts > 0, "segment assistance stopped progressing");
                remaining_attempts -= 1;
            }
            if let Some(published) = self.settled(count) {
                return published;
            }
            if
            // #[gamma::skip(cond.always_false, cond.always_true, cond.negate, unary.remove_not, reason = "interrupted campaign: timeout or out of memory")]
            !self.help() {
                break;
            }
        }
        let mut waiting = self.waiting.lock().unwrap_or_else(PoisonError::into_inner);
        if *waiting == 0 {
            // Registration and publication share an atomic word: either the
            // waiter sees the publication or the publisher sees the waiter.
            self.published.fetch_or(1, Ordering::AcqRel);
            #[cfg(test)]
            self.work.registrations.fetch_add(1, Ordering::Relaxed);
        }
        // #[gamma::skip(literal.int_decrement, stmt.delete_assign, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
        *waiting += 1;
        #[cfg(test)]
        if let Some(observer) = self.work.wait_observer.get() {
            observer.send(*waiting).unwrap();
        }
        let published = loop {
            if let Some(published) = self.settled(count) {
                break published;
            }
            // #[gamma::skip(stmt.delete_assign, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
            {
                #[cfg(not(test))]
                {
                    waiting = self.progressed.wait(waiting).unwrap_or_else(PoisonError::into_inner);
                }
                #[cfg(test)]
                {
                    let (guard, timeout) = self
                        .progressed
                        .wait_timeout(waiting, std::time::Duration::from_secs(10))
                        .unwrap_or_else(PoisonError::into_inner);
                    waiting = guard;
                    assert!(!timeout.timed_out(), "boundary publication failed to wake a registered reader");
                }
            }
        };
        *waiting -= 1;
        if *waiting == 0 {
            self.published.fetch_and(!1, Ordering::Relaxed);
            #[cfg(test)]
            self.work.deregistrations.fetch_add(1, Ordering::Relaxed);
        }
        published
    }

    /// How many boundaries are published, if at least `count` are or no more
    /// will be; none at all once the scan is abandoned.
    // #[gamma::skip(fn_value.none, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
    fn settled(&self, count: usize) -> Option<usize> {
        // #[gamma::skip(cond.always_false, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
        if self.abandoned.load(Ordering::Acquire) {
            // #[gamma::skip(option.some_to_none, return_value.default, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
            return Some(0);
        }
        // The scan finishes only after its last publication, so the count read
        // after seeing it finished is final.
        let finished = self.is_finished();
        let published = self.published.load(Ordering::Acquire) >> 1;
        // #[gamma::skip(logical.or_remove_left, logical.or_to_and, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
        (finished || published >= count).then_some(published)
    }
}

/// The boundary at one index and the summary of the segment at the same index,
/// kept together so the scan allocates once.
#[derive(Debug, Default)]
#[repr(align(64))]
struct Slot {
    boundary: OnceLock<Boundary>,
    summary: OnceLock<Summary>,
}

impl From<Boundary> for Slot {
    fn from(boundary: Boundary) -> Self {
        Self {
            boundary: OnceLock::from(boundary),
            summary: OnceLock::new(),
        }
    }
}

/// Abandons a scan when a thread summarizing a segment unwinds, so the
/// segment it claimed does not leave the readers waiting.
pub(super) struct AbandonOnUnwind<'splits, 'input>(pub(super) &'splits Splits<'input>);

impl Drop for AbandonOnUnwind<'_, '_> {
    // #[gamma::skip(fn_value.unit, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
    fn drop(&mut self) {
        // #[gamma::skip(cond.always_false, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
        if thread::panicking() {
            // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
            self.0.abandon();
        }
    }
}

/// How the input from the start is cut into segments, one for each chunk
/// target.
///
/// The targets lie a stride apart from the start, and the boundary due at a
/// target is the first record start at or after it: one past the first
/// record ending at or after the byte before it. Segment `k` therefore begins
/// at the byte before target `k`, segment 0 at the start, and each runs to the
/// next one or to the end of the input.
#[derive(Clone, Copy, Debug)]
struct Segments {
    origin: usize,
    len: usize,
    /// The bytes from the start to the end of the input, zero if the start
    /// lies past it.
    span: usize,
    stride: usize,
    count: usize,
}

impl Segments {
    fn new(len: usize, origin: usize, wanted: usize) -> Self {
        let span = len.saturating_sub(origin);
        // A stride in bytes rather than a count of records, because the record
        // count is not known until the scan has run, and bytes are what needs
        // balancing anyway.
        // #[gamma::skip(iter.max_to_min, reason = "interrupted campaign: timeout or out of memory")]
        let stride = span.div_ceil(wanted.max(1)).max(
            // #[gamma::skip(literal.int_decrement, tag = "equivalent", reason = "a positive span already has a positive ceiling quotient; an empty span has zero segments and never uses stride to form a target or range")]
            1,
        );
        // Only a target inside the input can be due a boundary.
        let count = if span == 0 { 0 } else { 1 + (span - 1) / stride };
        Self {
            origin,
            len,
            span,
            stride,
            count,
        }
    }

    fn begins(&self, segment: usize) -> usize {
        if segment == 0 {
            self.origin
        } else {
            self.origin + segment * self.stride - 1
        }
    }

    fn range(&self, segment: usize) -> Range<usize> {
        let end = if segment + 1 == self.count {
            self.len
        } else {
            self.begins(segment + 1)
        };
        self.begins(segment)..end
    }
}

/// What a segment holds, read as though it began outside quotes.
///
/// Beginning inside quotes instead flips the quote state at every byte, so
/// every ending read inside quotes is read outside them and the other way
/// round; the line feeds and the quotes themselves are the same either way.
#[derive(Clone, Copy, Debug, Default)]
struct Summary {
    /// Whether the quote state after the segment differs from before it.
    flips: bool,
    line_feeds: u64,
    endings: u64,
    /// Endings read outside quotes.
    unquoted: u64,
    /// The first ending read outside quotes.
    first_unquoted: Option<Ending>,
    /// The first ending read inside quotes, which is the first one outside
    /// them if the segment begins inside.
    first_quoted: Option<Ending>,
}

/// A record ending found by a segment summary.
#[derive(Clone, Copy, Debug)]
struct Ending {
    after: NonZeroUsize,
    /// Line feeds from the segment's first byte through the ending.
    line_feeds: u64,
}

/// Summarize the segment of `input` at `range`.
///
/// This is the scan work every parallel path divides among its threads, so it
/// does as little as it can get away with. It classifies the segment 64 bytes
/// at a time into quote, record-ending and line-feed masks, derives the quoted
/// region with a prefix XOR, and counts a block's lines and endings with a
/// population count. It locates no fields and assembles no records, which is
/// the point: field spans are most of the cost of parsing, and computing them
/// here would duplicate the work the workers do.
fn summarize(input: &[u8], dialect: Dialect, range: Range<usize>) -> Summary {
    let origin = range.start;
    let raw = quote_scan::summarize_segment(&input[range], dialect.quote, dialect.record_ending.byte());
    let map_ending = |ending: quote_scan::SegmentEnding| Ending {
        after: NonZeroUsize::new(origin + ending.after).expect("an ending consumes at least one byte"),
        line_feeds: ending.line_feeds,
    };
    Summary {
        flips: raw.flips,
        line_feeds: raw.line_feeds,
        endings: raw.endings,
        unquoted: raw.unquoted,
        first_unquoted: raw.first_unquoted.map(map_ending),
        first_quoted: raw.first_quoted.map(map_ending),
    }
}

/// The segment summaries folded so far, in order: the next segment, the quote
/// state, line and record it begins at.
#[derive(Debug)]
struct Fold {
    next: usize,
    in_quotes: bool,
    line: u64,
    record: u64,
}

impl Fold {
    const fn new(start: Boundary) -> Self {
        Self {
            next: 0,
            in_quotes: false,
            line: start.line,
            record: start.record,
        }
    }

    /// Fold the next segment's summary, handing `found` the boundary it
    /// settles, if any.
    // #[gamma::skip(fn_value.continue_default, reason = "interrupted campaign: timeout or out of memory")]
    fn segment<B>(&mut self, summary: &Summary, len: usize, found: impl FnOnce(Boundary) -> ControlFlow<B>) -> ControlFlow<B> {
        // Every segment after the first begins just before a target.
        let due = self.next > 0;
        // #[gamma::skip(literal.int_decrement, stmt.delete_assign, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
        self.next += 1;
        let (first, unquoted) = if self.in_quotes {
            (summary.first_quoted, summary.endings - summary.unquoted)
        } else {
            (summary.first_unquoted, summary.unquoted)
        };
        let settled = if due && let Some(ending) = first {
            // An ending on the last byte starts no record, and no later
            // ending is left to.
            (ending.after.get() < len).then_some(Boundary {
                byte: ending.after.get(),
                line: self.line + ending.line_feeds,
                record: self.record + 1,
            })
        } else {
            None
        };
        self.line += summary.line_feeds;
        self.record += unquoted;
        self.in_quotes ^= summary.flips;
        match settled {
            Some(boundary) => found(boundary),
            None => ControlFlow::Continue(()),
        }
    }

    /// The record number the input ends at, once every segment is folded.
    ///
    /// The end is one past the last record, counting a final record that has
    /// no ending of its own, so consecutive boundaries and the end delimit
    /// each chunk's record count as well as its bytes.
    fn end(&self, input: &[u8], dialect: Dialect, segments: Segments) -> u64 {
        // A record ending is never itself a quote, so the quote state after
        // the last byte is the state that byte was read in.
        let ends_on_record_ending = !self.in_quotes && input.last() == Some(&dialect.record_ending.byte());
        self.record + u64::from(segments.span > 0 && !ends_on_record_ending)
    }
}

/// Find the record boundaries that split `input` from `start` into up to
/// `wanted` chunks on one thread, handing each after `start` to `found` in
/// order, and return the record number the input ends at unless `found` stops
/// the scan first.
///
/// [`Splits`] finds the same boundaries with the segments summarized by many
/// threads.
//
// Summarizing on every thread that would otherwise wait, rather than on one
// scan thread, was measured on a 64 MiB document against a serial borrowed
// parse, as three interleaved pairs of 40 runs at load average 5.4 to 6.5 on
// 16 CPUs. The borrowed `fold` at auto width went from 4.9, 5.6 and 5.8 times
// faster than serial to 5.7, 6.0 and 6.1 by minimum time, and from 4.7, 5.1
// and 5.1 to 5.4, 5.6 and 5.9 by median. Its workers' waits for a chunk fell
// from 9 to 20 a run, totalling 28 to 52 ms, to 2 to 4 totalling 7 to 12 ms.
// The parallel index build at auto width, 5.4 to 6.3 times a serial index
// build by minimum before and 5.9 to 6.4 after, and the fold at two and four
// threads moved within noise. At load average 14 to 18 the fold showed no
// difference. Medians on this shared host vary by 10 to 20 percent. On one
// thread, `parallel_boundaries` counts 6,207,209 instructions on plain input
// and 5,817,873 on quoted, against 6,606,060 and 6,606,390 for one scan
// thread with targets that drift with each boundary. The divided scan is kept
// for the auto-width gain.
#[cfg(test)]
fn find_boundaries<B>(
    input: &[u8],
    dialect: Dialect,
    start: Boundary,
    wanted: usize,
    mut found: impl FnMut(Boundary) -> ControlFlow<B>,
) -> ControlFlow<B, u64> {
    let segments = Segments::new(input.len(), start.byte, wanted);
    let mut fold = Fold::new(start);
    for segment in 0..segments.count {
        let summary = summarize(input, dialect, segments.range(segment));
        fold.segment(&summary, input.len(), &mut found)?;
    }
    ControlFlow::Continue(fold.end(input, dialect, segments))
}

/// Every boundary [`find_boundaries`] finds, beginning with `start`.
#[cfg(test)]
fn boundaries(input: &[u8], dialect: Dialect, start: Boundary, wanted: usize) -> Vec<Boundary> {
    boundaries_and_end(input, dialect, start, wanted).0
}

/// [`boundaries`], along with the record number the input ends at.
#[cfg(test)]
fn boundaries_and_end(input: &[u8], dialect: Dialect, start: Boundary, wanted: usize) -> (Vec<Boundary>, u64) {
    let mut splits = vec![start];
    let ControlFlow::Continue(end) = find_boundaries(input, dialect, start, wanted, |boundary| {
        splits.push(boundary);
        ControlFlow::<Infallible>::Continue(())
    });
    (splits, end)
}

/// The scan the block summaries replaced, kept as an oracle: it visits each
/// quote, record ending and line feed in turn.
#[cfg(test)]
fn hit_boundaries_and_end(input: &[u8], dialect: Dialect, start: Boundary, wanted: usize) -> (Vec<Boundary>, u64) {
    use crate::search::StructuralBlocks;

    let Some(span) = input.len().checked_sub(start.byte) else {
        return (vec![start], start.record);
    };
    let mut splits = Vec::with_capacity(wanted.min(span).max(1));
    splits.push(start);
    let stride = span.div_ceil(wanted.max(1)).max(1);
    let quote = dialect.quote;
    let ending = dialect.record_ending.byte();

    let mut in_quotes = false;
    let mut line = start.line;
    let mut record = start.record;
    let mut target = start.byte.saturating_add(stride);

    for mut block in StructuralBlocks::new(&input[start.byte..], quote, ending, b'\n') {
        while let Some((offset, byte)) = block.next_match() {
            let at = start.byte + offset;
            if byte == quote {
                in_quotes = !in_quotes;
            }
            if byte == b'\n' {
                line += 1;
            }
            if byte == ending && !in_quotes {
                record += 1;
                let next = at + 1;
                if next >= target && next < input.len() {
                    splits.push(Boundary { byte: next, line, record });
                    while target <= next {
                        target = target.saturating_add(stride);
                    }
                }
            }
        }
    }

    let ends_on_record_ending = !in_quotes && input.last() == Some(&ending);
    if span > 0 && !ends_on_record_ending {
        record += 1;
    }
    (splits, record)
}

/// Split a CSV document into `wanted` chunks as the parallel paths do,
/// returning the number of chunks found and the record number it ends at.
#[cfg(any(test, feature = "benchmarking"))]
pub(crate) fn benchmark_boundaries(input: &[u8], wanted: usize) -> (usize, u64) {
    let start = Boundary {
        byte: 0,
        // #[gamma::skip(literal.int_decrement, literal.int_increment, tag = "equivalent", reason = "this benchmark returns only chunk count and terminal record number; the initial physical line affects only boundary line metadata, never boundary selection, scans, allocations, or those returned counts")]
        line: 1,
        record: 0,
    };
    // The parallel paths take the dialect at run time, so the scan must not be
    // specialized to the constant one.
    let dialect = core::hint::black_box(Dialect::CSV);
    let splits = Splits::new(input, dialect, start, wanted);
    splits.scan();
    (splits.chunk_count(), splits.reached().1)
}

#[cfg(test)]
mod tests {
    use core::sync::atomic::Ordering;
    use std::thread;

    use super::{AbandonOnUnwind, Boundary, Splits, boundaries, boundaries_and_end, hit_boundaries_and_end};
    use crate::config::{Dialect, RecordEnding};

    const START: Boundary = Boundary {
        byte: 0,
        line: 1,
        record: 0,
    };

    #[test]
    fn segment_claims_stop_without_advancing_after_exhaustion_or_abandonment() {
        let input = b"x\n".repeat(64);
        for abandoned in [false, true] {
            let splits = Splits::new(&input, Dialect::CSV, START, 8);
            if abandoned {
                assert_eq!(splits.claim(), Some(0));
                splits.abandon();
            } else {
                for segment in 0..splits.segments.count {
                    assert_eq!(splits.claim(), Some(segment));
                }
            }
            let claimed = splits.claimed.load(Ordering::Relaxed);
            for _ in 0..3 {
                assert_eq!(splits.claim(), None);
                assert_eq!(splits.claimed.load(Ordering::Relaxed), claimed);
            }
        }
    }

    #[test]
    fn scanning_without_waiters_never_takes_publication_wake_locks() {
        let input = b"x\n".repeat(64);
        let splits = Splits::new(&input, Dialect::CSV, START, 8);
        assert_eq!(splits.published.load(Ordering::Relaxed) & 1, 0);
        splits.scan();
        assert_eq!(splits.chunk_count(), 8);
        assert_eq!(splits.reached(), (input.len(), 64));
        assert_eq!(splits.work.wake_locks.load(Ordering::Relaxed), 1);
        assert_eq!(splits.work.notifications.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn ready_summaries_are_folded_by_the_last_scanner_unless_abandoned() {
        let input = b"x\n".repeat(64);
        for abandoned in [false, true] {
            let splits = Splits::new(&input, Dialect::CSV, START, 8);
            while let Some(segment) = splits.claim() {
                let summary = super::summarize(&input, Dialect::CSV, splits.segments.range(segment));
                splits.slots[segment].summary.set(summary).unwrap();
            }
            if abandoned {
                splits.abandon();
            }
            splits.scan();
            if abandoned {
                assert_eq!(splits.fold.lock().unwrap().next, 0);
                assert_eq!(splits.chunk_count(), 1);
                assert!(!splits.is_finished());
            } else {
                assert_eq!(splits.fold.lock().unwrap().next, 8);
                assert_eq!(splits.chunk_count(), 8);
                assert_eq!(splits.reached(), (input.len(), 64));
            }
        }
    }

    #[test]
    fn chunk_and_existence_queries_summarize_only_through_the_requested_boundary() {
        let input = b"x\n".repeat(64);
        for index in 0..4 {
            let splits = Splits::new(&input, Dialect::CSV, START, 8);
            assert!(splits.exists(index));
            assert_eq!(splits.claimed.load(Ordering::Relaxed), if index == 0 { 0 } else { index + 1 });
            let splits = Splits::new(&input, Dialect::CSV, START, 8);
            let (start, end) = splits.chunk(index).unwrap();
            assert_eq!(
                start,
                Boundary {
                    byte: index * 16,
                    line: (index * 8 + 1) as u64,
                    record: (index * 8) as u64
                }
            );
            assert_eq!(end, Some((index + 1) * 16));
            assert_eq!(splits.claimed.load(Ordering::Relaxed), index + 2);
            assert!(!splits.is_finished());
        }
    }

    fn wait_until_registered(splits: &Splits<'_>, registration: &std::sync::mpsc::Receiver<usize>, expected: usize) {
        assert_eq!(registration.recv_timeout(std::time::Duration::from_secs(30)).unwrap(), expected);
        // The worker releases this lock when it enters the condition wait.
        assert_eq!(*splits.waiting.lock().unwrap(), expected);
    }

    #[test]
    fn staggered_readers_share_registration_until_the_last_reader_finishes() {
        let input = b"x\n".repeat(64);
        let splits = Splits::new(&input, Dialect::CSV, START, 8);
        let (observer, registration) = std::sync::mpsc::channel();
        splits.work.wait_observer.set(observer).unwrap();
        let mut claimed = core::iter::from_fn(|| splits.claim());
        let segments: Vec<_> = claimed.by_ref().collect();
        assert_eq!(segments.len(), 8);
        thread::scope(|scope| {
            let (send, receive) = std::sync::mpsc::channel();
            let splitter = &splits;
            let first = scope.spawn(move || {
                let result = splitter.wait_for(2);
                send.send(result).unwrap();
                result
            });
            wait_until_registered(&splits, &registration, 1);
            assert_eq!(splits.published.load(Ordering::Acquire) & 1, 1);
            assert_eq!(splits.work.registrations.load(Ordering::Relaxed), 1);
            let second = scope.spawn(|| splits.wait_for(3));
            wait_until_registered(&splits, &registration, 2);
            assert_eq!(splits.published.load(Ordering::Acquire) & 1, 1);
            assert_eq!(splits.work.registrations.load(Ordering::Relaxed), 1);
            let mut segments = segments.into_iter();
            while splits.chunk_count() < 2 {
                splits.summarize_claimed(segments.next().unwrap());
            }
            assert_eq!(splits.chunk_count(), 2);
            assert_eq!(receive.recv_timeout(std::time::Duration::from_secs(30)).unwrap(), 2);
            assert_eq!(first.join().unwrap(), 2);
            assert_eq!(*splits.waiting.lock().unwrap(), 1);
            assert_eq!(splits.published.load(Ordering::Acquire) & 1, 1);
            assert_eq!(splits.work.deregistrations.load(Ordering::Relaxed), 0);
            for segment in segments {
                splits.summarize_claimed(segment);
            }
            assert!(second.join().unwrap() >= 3);
        });
        assert_eq!(*splits.waiting.lock().unwrap(), 0);
        assert_eq!(splits.published.load(Ordering::Acquire) & 1, 0);
        assert_eq!(splits.work.deregistrations.load(Ordering::Relaxed), 1);
        assert_eq!(splits.reached(), (input.len(), 64));
    }

    #[test]
    fn unpublished_boundaries_are_not_reported_as_settled_or_reached() {
        let splits = Splits::new(b"a\nb\nc\n", Dialect::CSV, START, 3);
        assert_eq!(*splits.waiting.lock().expect("waiter lock"), 0);
        assert_eq!(splits.settled(1), Some(1));
        assert_eq!(splits.settled(2), None);
        assert_eq!(splits.reached(), (0, 0));
        assert_eq!(splits.slot(0), Some(START));
        assert_eq!(splits.slot(1), None);
        assert_eq!(splits.slot(usize::MAX), None);
        let next = Boundary {
            byte: 2,
            line: 2,
            record: 1,
        };
        splits.slots[1].boundary.set(next).expect("one publication");
        splits.published.store(4, Ordering::Release);
        assert_eq!(splits.settled(2), Some(2));
        assert_eq!(splits.settled(3), None);
        assert_eq!(splits.reached(), (2, 1));
        splits.abandon();
        assert_eq!(splits.settled(usize::MAX), Some(0));
        assert_eq!(splits.chunk(0), None);
    }

    #[test]
    fn split_slot_capacity_is_bounded_by_bytes_and_requested_chunks() {
        for len in 0..=17 {
            let input = vec![b'\n'; len];
            for wanted in [0, 1, 2, 3, 7, 100, usize::MAX] {
                let splits = Splits::new(&input, Dialect::CSV, START, wanted);
                assert!(splits.most_chunks() >= 1);
                assert!(splits.most_chunks() <= len.max(1));
                assert!(splits.most_chunks() <= wanted.max(1));
                splits.scan();
                assert!(splits.chunk_count() <= splits.most_chunks());
                assert_eq!(splits.reached(), (len, u64::try_from(len).expect("small input")));
                assert_eq!(splits.first_chunks(usize::MAX).count(), splits.chunk_count());
            }
        }
    }

    #[test]
    fn abandoning_during_publication_stops_the_active_fold() {
        use std::time::{Duration, Instant};

        let input = b"a\n".repeat(64);
        let splits = Splits::new(&input, Dialect::CSV, START, 8);
        for segment in 0..splits.segments.count {
            splits.slots[segment]
                .summary
                .set(super::summarize(&input, Dialect::CSV, splits.segments.range(segment)))
                .expect("one summary per segment");
        }
        thread::scope(|scope| {
            let waiting = splits.waiting.lock().expect("waiting lock");
            splits.published.fetch_or(1, Ordering::AcqRel);
            let folding = scope.spawn(|| splits.advance());
            let deadline = Instant::now() + Duration::from_mins(1);
            while splits.published.load(Ordering::Acquire) >> 1 == 1 {
                assert!(Instant::now() < deadline, "the fold did not publish its first boundary");
                thread::yield_now();
            }
            let abandoning = scope.spawn(|| splits.abandon());
            while !splits.abandoned.load(Ordering::Acquire) {
                assert!(Instant::now() < deadline, "the scan was not abandoned");
                thread::yield_now();
            }
            drop(waiting);
            folding.join().expect("the active fold exits");
            abandoning.join().expect("abandon wakes readers");
        });
        assert_eq!(splits.published.load(Ordering::Acquire) >> 1, 2);
        assert!(!splits.is_finished());
        assert_eq!(splits.chunk(0), None);
        assert!(splits.publish(START).is_break());
    }

    /// Every position a record may legally begin at, found the slow way.
    ///
    /// This is the oracle the splitter is checked against: a byte-at-a-time
    /// walk that knows where the quoted regions are.
    fn record_starts(input: &[u8]) -> Vec<usize> {
        let mut starts = vec![0];
        let mut in_quotes = false;
        for (at, &byte) in input.iter().enumerate() {
            if byte == b'"' {
                in_quotes = !in_quotes;
            } else if byte == b'\n' && !in_quotes && at + 1 < input.len() {
                starts.push(at + 1);
            }
        }
        starts
    }

    /// A document whose quoted field holds a delimiter, a record ending and a
    /// doubled quote, so a boundary landing anywhere inside it would split a
    /// field, a record, or an escape in half.
    const HOSTILE: &[u8] = b"a,b\n\"x,y\nz\"\"w\",c\nd,e\n\"p\nq\",r\ns,t\n";

    #[test]
    fn a_boundary_never_lands_inside_a_quoted_field() {
        let legal = record_starts(HOSTILE);
        // Sweeping the requested count sweeps the stride over every byte
        // position, so the scan is asked to split at each byte of the quoted
        // fields in turn.
        for wanted in 1..=HOSTILE.len() * 2 {
            for split in boundaries(HOSTILE, Dialect::CSV, START, wanted) {
                assert!(
                    legal.contains(&split.byte),
                    "wanted {wanted} split at {} which is not a record start",
                    split.byte
                );
            }
        }
    }

    #[test]
    #[expect(
        clippy::naive_bytecount,
        reason = "an oracle for a fast scan should be the slow obvious thing, and these documents are tiny"
    )]
    fn boundaries_carry_the_line_and_record_a_serial_parse_would_have() {
        let splits = boundaries(HOSTILE, Dialect::CSV, START, HOSTILE.len());
        for split in splits {
            let prefix = &HOSTILE[..split.byte];
            let lines = u64::try_from(prefix.iter().filter(|&&byte| byte == b'\n').count()).expect("a test document short enough to count");
            assert_eq!(split.line, 1 + lines, "line at {}", split.byte);
            assert_eq!(
                split.record,
                u64::try_from(
                    record_starts(HOSTILE)
                        .iter()
                        .filter(|&&start| start <= split.byte && start > 0)
                        .count()
                )
                .expect("a test document short enough to count"),
                "record at {}",
                split.byte
            );
        }
    }

    #[test]
    fn boundaries_are_ordered_and_start_where_asked() {
        let start = Boundary {
            byte: 4,
            line: 2,
            record: 1,
        };
        let splits = boundaries(HOSTILE, Dialect::CSV, start, 4);
        assert_eq!(splits[0], start);
        assert!(splits.windows(2).all(|pair| pair[0].byte < pair[1].byte));
        assert!(splits.iter().all(|split| split.byte < HOSTILE.len()));
    }

    #[test]
    fn a_document_with_nothing_to_split_yields_one_chunk() {
        assert_eq!(boundaries(b"", Dialect::CSV, START, 8).len(), 1);
        assert_eq!(boundaries(b"a,b", Dialect::CSV, START, 8).len(), 1);
        assert_eq!(boundaries(b"a,b\n", Dialect::CSV, START, 8).len(), 1);
    }

    #[test]
    fn the_end_counts_every_record_including_an_unterminated_last_one() {
        let end = |input: &[u8], start: Boundary| boundaries_and_end(input, Dialect::CSV, start, 4).1;
        assert_eq!(end(b"", START), 0);
        assert_eq!(end(b"a,b", START), 1);
        assert_eq!(end(b"a,b\n", START), 1);
        assert_eq!(end(b"a,b\n\n", START), 2);
        assert_eq!(end(HOSTILE, START), 5);
        assert_eq!(end(&HOSTILE[..HOSTILE.len() - 1], START), 5);
        assert_eq!(end(b"\"a\nb\"", START), 1);
        assert_eq!(end(b"x\n\"a\n", START), 2);
        for len in 1..=HOSTILE.len() {
            let prefix = &HOSTILE[..len];
            assert_eq!(
                end(prefix, START),
                u64::try_from(record_starts(prefix).len()).expect("a short test document"),
                "records in {prefix:?}"
            );
        }
        let second = Boundary {
            byte: 4,
            line: 2,
            record: 1,
        };
        assert_eq!(end(HOSTILE, second), 5);
        let at_end = Boundary {
            byte: HOSTILE.len(),
            line: 7,
            record: 5,
        };
        assert_eq!(end(HOSTILE, at_end), 5);
        let beyond = Boundary {
            byte: HOSTILE.len() + 1,
            ..at_end
        };
        assert_eq!(end(HOSTILE, beyond), 5);
        assert_eq!(
            boundaries_and_end(HOSTILE, Dialect::CSV, START, 3).0,
            boundaries(HOSTILE, Dialect::CSV, START, 3)
        );
    }

    fn slow_boundaries(input: &[u8], start: Boundary, wanted: usize) -> Vec<Boundary> {
        let mut splits = vec![start];
        let Some(tail) = input.get(start.byte..) else {
            return splits;
        };
        if tail.is_empty() {
            return splits;
        }

        let stride = tail.len().div_ceil(wanted.max(1)).max(1);
        let mut in_quotes = false;
        let mut line = start.line;
        let mut record = start.record;
        let mut target = start.byte.saturating_add(stride);
        for (offset, &byte) in tail.iter().enumerate() {
            let at = start.byte + offset;
            if byte == b'"' {
                in_quotes = !in_quotes;
            }
            if byte == b'\n' {
                line += 1;
            }
            if byte == b'\n' && !in_quotes {
                record += 1;
                let next = at + 1;
                if next >= target && next < input.len() {
                    splits.push(Boundary { byte: next, line, record });
                    while target <= next {
                        target = target.saturating_add(stride);
                    }
                }
            }
        }
        splits
    }

    #[test]
    fn requested_chunk_counts_match_the_bytewise_oracle_exactly() {
        for wanted in 0..=HOSTILE.len() * 2 {
            assert_eq!(
                boundaries(HOSTILE, Dialect::CSV, START, wanted),
                slow_boundaries(HOSTILE, START, wanted),
                "wanted {wanted}"
            );
        }

        let at_end = Boundary {
            byte: HOSTILE.len(),
            line: 7,
            record: 5,
        };
        assert_eq!(boundaries(HOSTILE, Dialect::CSV, at_end, 4), [at_end]);
        let beyond = Boundary {
            byte: HOSTILE.len() + 1,
            ..at_end
        };
        assert_eq!(boundaries(HOSTILE, Dialect::CSV, beyond, 4), [beyond]);
    }

    /// A small deterministic generator, so a failure is reproducible from its
    /// seed.
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        fn below(&mut self, bound: usize) -> usize {
            usize::try_from(self.next() % bound.max(1) as u64).expect("a bound that fits")
        }
    }

    /// Quote and record-ending bytes the splitter must honor, including a quote
    /// that is a line feed and bytes that are zero, which the scan's padding
    /// would otherwise match.
    const DIALECT_BYTES: [(u8, u8); 7] = [
        (b'"', b'\n'),
        (b'"', b'|'),
        (b'\'', b'\n'),
        (b'\'', b'|'),
        (b'\n', b'|'),
        (0, b'\n'),
        (b'"', 0),
    ];

    fn dialect(quote: u8, ending: u8) -> Dialect {
        Dialect {
            quote,
            record_ending: if ending == b'\n' {
                RecordEnding::Newline
            } else {
                RecordEnding::Byte(ending)
            },
            ..Dialect::CSV
        }
    }

    /// Input of no particular shape, dense in the bytes the scan reacts to:
    /// quotes left unbalanced, quotes and endings on and either side of every
    /// block edge, carriage returns before endings, and lengths on both sides
    /// of a block.
    fn hostile_input(rng: &mut Rng, quote: u8, ending: u8) -> Vec<u8> {
        let len = match rng.below(4) {
            0 => rng.below(70),
            1 => rng.below(300),
            _ => rng.below(2_000),
        };
        let alphabet = [quote, ending, b'\n', b'\r', b',', b'a', b'"', b'|'];
        let mut input = Vec::with_capacity(len);
        for _ in 0..len {
            let byte = if rng.below(3) == 0 {
                b'a'
            } else {
                alphabet[rng.below(alphabet.len())]
            };
            if byte == ending && rng.below(2) == 0 {
                input.push(b'\r');
            }
            input.push(byte);
        }
        for edge in [31, 32, 33, 63, 64, 65, 127, 128, 255, 256, 511, 512] {
            if let Some(byte) = input.get_mut(edge) {
                *byte = match rng.below(3) {
                    0 => quote,
                    1 => ending,
                    _ => *byte,
                };
            }
        }
        input
    }

    /// [`boundaries_and_end`] the slow way, one byte at a time, for any quote
    /// and record ending.
    fn slow_boundaries_and_end(input: &[u8], quote: u8, ending: u8, start: Boundary, wanted: usize) -> (Vec<Boundary>, u64) {
        let mut splits = vec![start];
        let Some(tail) = input.get(start.byte..) else {
            return (splits, start.record);
        };
        let stride = tail.len().div_ceil(wanted.max(1)).max(1);
        let mut in_quotes = false;
        let mut line = start.line;
        let mut record = start.record;
        let mut target = start.byte.saturating_add(stride);
        let mut open = false;
        for (offset, &byte) in tail.iter().enumerate() {
            let at = start.byte + offset;
            if byte == quote {
                in_quotes = !in_quotes;
            }
            if byte == b'\n' {
                line += 1;
            }
            open = true;
            if byte == ending && !in_quotes {
                record += 1;
                open = false;
                let next = at + 1;
                if next >= target && next < input.len() {
                    splits.push(Boundary { byte: next, line, record });
                    while target <= next {
                        target = target.saturating_add(stride);
                    }
                }
            }
        }
        (splits, record + u64::from(open))
    }

    #[test]
    fn the_block_scan_matches_the_hit_scan_it_replaced() {
        let mut rng = Rng(0x0b10_c5ca_9b17_5ca9);
        for case in 0..if cfg!(miri) { 32 } else { 6_000 } {
            let (quote, ending) = DIALECT_BYTES[case % DIALECT_BYTES.len()];
            let mut input = hostile_input(&mut rng, quote, ending);
            if case % 5 == 0 {
                // A quoted field spanning several blocks, so whole blocks are
                // read inside quotes and chunk targets land in it.
                let at = rng.below(input.len() + 1);
                let field = core::iter::once(quote)
                    .chain((0..rng.below(400)).map(|index| [ending, b'a', b'\n'][index % 3]))
                    .chain([quote, ending]);
                input.splice(at..at, field);
            }
            let start = match rng.below(4) {
                0 => Boundary {
                    byte: rng.below(input.len() + 2),
                    line: 1 + rng.next() % 100,
                    record: rng.next() % 100,
                },
                _ => START,
            };
            let wanted = match rng.below(4) {
                0 => rng.below(8),
                1 => rng.below(input.len() * 2 + 1),
                2 => input.len() + rng.below(4),
                _ => 1 + rng.below(64),
            };
            let dialect = dialect(quote, ending);
            assert_eq!(
                boundaries_and_end(&input, dialect, start, wanted),
                hit_boundaries_and_end(&input, dialect, start, wanted),
                "case {case}: quote {quote} ending {ending} start {start:?} wanted {wanted} \
                 input {input:?}"
            );
        }
    }

    #[test]
    fn generated_hostile_inputs_match_the_bytewise_oracle_in_every_dialect() {
        let mut rng = Rng(0x0dd5_eed5_1a7e_c0de);
        for case in 0..if cfg!(miri) { 32 } else { 3_000 } {
            let (quote, ending) = DIALECT_BYTES[case % DIALECT_BYTES.len()];
            let input = hostile_input(&mut rng, quote, ending);
            let start = if rng.below(4) == 0 {
                Boundary {
                    byte: rng.below(input.len() + 2),
                    line: 1 + rng.next() % 100,
                    record: rng.next() % 100,
                }
            } else {
                START
            };
            let wanted = match rng.below(3) {
                0 => rng.below(8),
                1 => rng.below(input.len() * 2 + 1),
                _ => 1 + rng.below(64),
            };
            let got = boundaries_and_end(&input, dialect(quote, ending), start, wanted);
            let want = slow_boundaries_and_end(&input, quote, ending, start, wanted);
            assert_eq!(
                got, want,
                "case {case}: quote {quote} ending {ending} start {start:?} wanted {wanted} \
                 input {input:?}"
            );
        }
    }

    /// Every chunk `splits` hands out, read from index 0 until it has no more.
    fn read_chunks(splits: &Splits<'_>) -> Vec<(Boundary, Option<usize>)> {
        (0..).map_while(|index| splits.chunk(index)).collect()
    }

    #[test]
    fn chunks_read_while_the_scan_runs_are_the_ones_it_finds() {
        let mut rng = Rng(0x5ca1_ab1e_c0ff_ee00);
        for case in 0..if cfg!(miri) { 32 } else { 600 } {
            let (quote, ending) = DIALECT_BYTES[case % DIALECT_BYTES.len()];
            let input = hostile_input(&mut rng, quote, ending);
            let start = if rng.below(4) == 0 {
                Boundary {
                    byte: rng.below(input.len() + 2),
                    line: 1 + rng.next() % 100,
                    record: rng.next() % 100,
                }
            } else {
                START
            };
            let wanted = match rng.below(3) {
                0 => rng.below(8),
                1 => rng.below(input.len() * 2 + 1),
                _ => 1 + rng.below(64),
            };
            let dialect = dialect(quote, ending);
            let (want, end) = boundaries_and_end(&input, dialect, start, wanted);
            let want_chunks = want
                .iter()
                .enumerate()
                .map(|(index, &boundary)| (boundary, want.get(index + 1).map(|next| next.byte)))
                .collect::<Vec<_>>();
            let limit = rng.below(want.len() + 3);

            let splits = Splits::new(&input, dialect, start, wanted);
            let (chunks, first) = thread::scope(|scope| {
                let first = scope.spawn(|| splits.first_chunks(limit).collect::<Vec<_>>());
                let chunks = scope.spawn(|| read_chunks(&splits));
                // Readers summarize segments themselves, so they need no
                // thread scanning for them.
                if case % 2 == 0 {
                    splits.scan();
                }
                (
                    chunks.join().expect("the reader does not panic"),
                    first.join().expect("the reader does not panic"),
                )
            });

            let context = format!(
                "case {case}: quote {quote} ending {ending} start {start:?} wanted {wanted} \
                 input {input:?}"
            );
            assert_eq!(chunks, want_chunks, "{context}");
            assert_eq!(first, (0..limit.min(want.len())).collect::<Vec<_>>(), "{context}");
            assert_eq!(splits.chunk_count(), want.len(), "{context}");
            assert!(splits.most_chunks() >= want.len(), "{context}");
            assert_eq!(splits.reached().1, end, "{context}");
            assert_eq!(read_chunks(&splits), want_chunks, "a finished scan, {context}");
            splits.scan();
            assert_eq!(splits.chunk_count(), want.len(), "a second scan, {context}");
        }
    }

    #[test]
    fn a_reader_waits_only_until_the_chunk_it_asks_for_is_known() {
        let input = b"a\nb\nc\nd\n".repeat(64);
        let splits = Splits::new(&input, Dialect::CSV, START, 8);
        assert_eq!(splits.reached(), (0, 0), "nothing is numbered before the scan");
        assert!(splits.exists(0), "the first chunk is known before the scan");
        thread::scope(|scope| {
            let third = scope.spawn(|| splits.chunk(2));
            let past = scope.spawn(|| splits.chunk(8));
            splits.scan();
            assert_eq!(
                third.join().expect("the reader does not panic"),
                Some((
                    Boundary {
                        byte: 128,
                        line: 65,
                        record: 64,
                    },
                    Some(192)
                ))
            );
            assert_eq!(past.join().expect("the reader does not panic"), None);
        });
        assert_eq!(splits.reached(), (input.len(), 256));
    }

    /// Claim every segment of `splits`, as though other threads were
    /// summarizing them, so a reader can only wait.
    fn claim_every_segment(splits: &Splits<'_>) {
        splits.claimed.store(splits.segments.count, Ordering::Relaxed);
    }

    #[test]
    fn abandoning_releases_every_reader_and_stops_the_scan() {
        let input = b"a\nb\nc\nd\n".repeat(64);
        let splits = Splits::new(&input, Dialect::CSV, START, 8);
        claim_every_segment(&splits);
        thread::scope(|scope| {
            let waiting = scope.spawn(|| splits.chunk(3));
            let spawning = scope.spawn(|| splits.first_chunks(8).count());
            splits.abandon();
            assert_eq!(waiting.join().expect("the reader does not panic"), None);
            assert!(spawning.join().expect("the reader does not panic") <= 1);
        });
        assert_eq!(splits.chunk(0), None, "even the first chunk is withdrawn");
        assert!(!splits.exists(0));
        splits.claimed.store(0, Ordering::Relaxed);
        splits.scan();
        assert_eq!(splits.chunk_count(), 1, "the scan stops before its first segment");
        assert_eq!(splits.reached(), (0, 0), "an abandoned scan never finishes");
    }

    #[test]
    fn a_scan_that_unwinds_releases_its_readers() {
        let input = b"a\nb\nc\nd\n".repeat(64);
        let splits = Splits::new(&input, Dialect::CSV, START, 8);
        claim_every_segment(&splits);
        thread::scope(|scope| {
            let waiting = scope.spawn(|| splits.chunk(3));
            let unwound = scope.spawn(|| {
                let _release = AbandonOnUnwind(&splits);
                std::panic::resume_unwind(Box::new("the scan unwound"));
            });
            assert!(unwound.join().is_err());
            assert_eq!(waiting.join().expect("the reader does not panic"), None);
        });

        let unscanned = Splits::new(&input, Dialect::CSV, START, 8);
        drop(AbandonOnUnwind(&unscanned));
        assert!(unscanned.exists(7), "a summary that returns does not abandon the scan");
    }
}
