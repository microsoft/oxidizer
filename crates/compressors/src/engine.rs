// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::mem::MaybeUninit;
use std::num::{NonZeroU64, NonZeroUsize};

use bytesbuf::alloc::BufferAllocator;
use bytesbuf::{BytesBuf, BytesView};

use crate::core::{Destination, Output};
use crate::error::{Error, Result};
use crate::limits::BufferedFallbacks;

/// Maximum input consumed by one public `pull` call.
///
/// A megabyte, written as a plain literal rather than as `1024 * 1024` so the constant carries no
/// arithmetic: this is tuning that bounds how much work one call does, never what it produces, so a
/// mutation of that arithmetic changes no observable result.
///
/// Chosen as a conservative starting point rather than from measurement, and it is free to move.
/// The rule it has to satisfy is that one `pull` returns soon enough not to monopolize the caller's
/// thread or task, while staying far enough above a typical chunk size that ordinary messages are
/// never split across calls for want of budget.
const MAX_INPUT_PER_PULL: usize = 1_048_576;

/// Maximum engine calls made by one public `pull` call.
///
/// The same rule as [`MAX_INPUT_PER_PULL`], for the case where an engine consumes little per step:
/// a pathological input must not turn one `pull` into an unbounded loop. Small enough to yield
/// promptly, large enough that a well-behaved engine never hits it. Also a starting point rather
/// than a measured optimum.
const MAX_STEPS_PER_PULL: usize = 64;

/// Enough room for the largest deflate sync-flush marker plus one spare byte.
const MIN_FLUSH_OUTPUT: usize = 7;

/// What the encoder does with the input supplied to one engine step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Operation {
    Process,
    Flush,
    Finish,
}

/// The outcome of a single engine step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Step {
    /// The engine can do more work, given more input or more output space.
    Continue,
    /// A requested resumable flush completed.
    FlushComplete,
    /// The engine reached the end of a compressed stream.
    StreamEnd,
}

/// What a decoder wants to do after one compressed stream ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StreamEnd {
    /// The logical input is complete. Preserve any unconsumed bytes as a remainder.
    Complete,
    /// The stream is complete only when the caller confirms EOF.
    AwaitEof,
    /// Reset the engine and accept another compressed stream.
    NextStream,
}

/// Drives one direction of a compression algorithm, step by step, as the [`Pump`] calls it.
///
/// # Safety
///
/// [`Codec::step`] reports how many output bytes it wrote, and that count is load-bearing:
/// [`Pump::pull`] hands back the engine's uninitialized spare capacity and then declares exactly
/// that many bytes initialized. An implementation must therefore leave `output[..produced]`
/// genuinely initialized when it returns, and must never read from `output`, write past
/// `output.len()`, or touch memory outside the two slices it was given. Reporting a count it did not
/// write exposes uninitialized memory to the caller.
///
/// Every implementation must write through an API that accepts uninitialized memory, or initialize
/// the slice before writing. The three backend families in this crate split two to one: `flate`
/// writes through `flate2`'s `*_uninit` entry points and zstd through `zstd_safe::WriteBuf`, while
/// brotli initializes the slice before handing it to an encoder that takes `&mut [u8]`. Each family
/// implements this trait twice, once for compression and once for decompression.
pub(crate) unsafe trait Codec {
    /// Runs a single engine step.
    ///
    /// Returns the step outcome, the number of input bytes consumed, and the number of output
    /// bytes written to the front of `output`.
    ///
    /// `operation` is only `Flush` or `Finish` on the final slice of the currently pending input.
    /// A [`BytesView`] is a chain of segments, so signaling either operation on an earlier segment
    /// can flush or finalize at the wrong boundary.
    ///
    /// The reported output count carries the safety obligation described on the trait.
    fn step(&mut self, input: &[u8], output: &mut [MaybeUninit<u8>], operation: Operation) -> Result<(Step, usize, usize)>;

    /// Called when [`Codec::step`] reported [`Step::StreamEnd`].
    ///
    /// Defaults to a complete, single-stream container. Engines whose containers can continue
    /// (trailing data, concatenated streams, strict EOF checks) override this.
    fn stream_ended(&mut self) -> Result<StreamEnd> {
        Ok(StreamEnd::Complete)
    }

    /// Validates the cumulative byte counts, for engines that enforce limits.
    // Replacing this default with `Ok(())` has no observable effect.
    // #[gamma::skip(fn_value.ok, parameter.default_shadow, tag = "equivalent", reason = "This default discards all three count parameters and returns Ok(()) for every input")]
    fn check_limits(&self, total_in: u64, total_out: u64, streams: u64) -> Result<()> {
        let _ = (total_in, total_out, streams);
        Ok(())
    }

    /// Returns the remaining absolute output budget, if one is configured.
    // A small constant reduces each step to a few bytes without changing the result.
    // That can exceed the mutation harness's time budget before an assertion is reached.
    // #[gamma::skip(parameter.default_shadow, tag = "equivalent", reason = "The default output budget is None independently of the unused total_out parameter")]
    fn remaining_output(&self, _total_out: u64) -> Option<u64> {
        None
    }

    /// Returns the maximum number of streams that this engine can decode.
    fn max_streams(&self) -> Option<u64> {
        None
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    /// Accepting input.
    Open,
    /// Draining a resumable flush. `end_after` queues finalization behind it.
    Flushing { end_after: bool },
    /// The caller signaled the end of input. Drain the engine.
    Finishing,
    /// A compressed stream ended and the decoder is waiting for another one or EOF.
    BetweenStreams,
    /// A single stream ended and strict trailing-data validation is waiting for EOF.
    AwaitingEof,
    /// The configured stream-count limit was reached. Only EOF is now valid.
    AtStreamLimit { maximum: u64 },
    /// The engine reported end of stream.
    Done,
    /// A fatal engine error occurred. Native state must never be entered again.
    Failed,
}

/// The next action after a stream end updates [`State`].
///
/// Computed alongside the new `State` in the same match so the loop never needs a second,
/// redundant match over `State`, which otherwise needs an unreachable catch-all arm.
enum StreamContinuation {
    /// Keep pumping without returning to the caller.
    Loop,
    /// Report [`Output::NeedInput`] to the caller.
    NeedInput,
    /// Report [`Output::Done`] to the caller.
    Done,
}

/// Moves bytes between a [`BytesView`] source and a [`BytesBuf`] sink through a [`Codec`].
///
/// This is where the impedance match happens: `BytesView` is a chain of segments with no
/// contiguous representation, and `BytesBuf` exposes its spare capacity one uninitialized segment
/// at a time. Both are fed to the engine a segment at a time, so no intermediate copy is needed
/// and no `std::io` trait is involved.
#[derive(Debug)]
pub(crate) struct Pump {
    chunk_size: usize,
    input: BytesView,
    output: BytesBuf<BufferAllocator>,
    total_in: u64,
    total_out: u64,
    streams: u64,
    state: State,
    buffered: BufferedFallbacks,
}

/// Whether one `pull` has done enough work to return control.
///
/// An unconditional `false` lets one call run until the stream ends. An unconditional `true`
/// unconditionally makes it report progress without ever advancing.
// Either answer leaves every drain loop spinning, so those mutants hang rather than failing and
// mutation testing records a timeout instead of a verdict.
fn yields_to_the_caller(steps: usize, input_work: usize) -> bool {
    steps >= MAX_STEPS_PER_PULL || input_work >= MAX_INPUT_PER_PULL
}

/// Whether an engine step moved neither input nor output, which means it is stuck.
///
/// This is the engine's only guard against an engine that can never finish.
// Answering `false` unconditionally removes that guard, so the mutant hangs rather than failing.
fn made_no_progress(consumed: usize, produced: usize) -> bool {
    consumed == 0 && produced == 0
}

/// The tighter of two optional bounds, where absent means unbounded.
// A mutant answering a small constant is not wrong, only slow.
// Through `remaining_output` it shrinks the per-step slice to the probe byte,
// so the pump produces the right bytes one at a time and the harness times out instead of reaching
// a verdict. A `None` result loosens a bound, and tests catch that change. Tests also mutate and
// catch `Pump::max_streams`, the other caller.
fn tighter(engine: Option<u64>, buffered: Option<u64>) -> Option<u64> {
    match (engine, buffered) {
        (Some(engine), Some(buffered)) => Some(engine.min(buffered)),
        (bound, None) | (None, bound) => bound,
    }
}

impl Pump {
    pub(crate) fn new(allocator: BufferAllocator, chunk_size: NonZeroUsize) -> Self {
        Self {
            chunk_size: chunk_size.get(),
            input: BytesView::new(),
            output: BytesBuf::new_in(allocator),
            total_in: 0,
            total_out: 0,
            streams: 0,
            state: State::Open,
            buffered: BufferedFallbacks::default(),
        }
    }

    /// Sets the bounds that apply while a caller accumulates the whole output.
    ///
    /// Separate from the engine's own limits because they are not properties of the format: the
    /// same decompressor is safe to stream unbounded and unsafe to buffer unbounded, so these
    /// exist only for [`Destination::Buffer`] and the engine's own bounds apply either way.
    pub(crate) const fn with_buffered_fallbacks(mut self, fallbacks: BufferedFallbacks) -> Self {
        self.buffered = fallbacks;
        self
    }

    /// The buffering fallbacks in force for this destination.
    ///
    /// Empty for [`Destination::Stream`]: each chunk is consumed and dropped, so neither cumulative
    /// output nor stream count measures anything the caller retains. Bounding them can stop long
    /// streams for no benefit.
    const fn buffered(&self, into: Destination) -> BufferedFallbacks {
        match into {
            Destination::Buffer => self.buffered,
            Destination::Stream => BufferedFallbacks {
                output_len: None,
                streams: None,
            },
        }
    }

    /// The output budget still available, narrowing the engine's own bound by the buffering ceiling.
    ///
    /// The tighter bound decides. Either bound can be absent.
    // A mutant that answers a small constant is not wrong, only slow: the step loop always offers
    // at least the probe byte, so the pump still produces exactly the right bytes, one per step.
    // Every drain loop then needs one step per byte and mutation testing records a timeout instead
    // of a verdict. Tests detect `None`, which is the answer that loosens the bound.
    fn remaining_output(&self, codec: &impl Codec, into: Destination) -> Option<u64> {
        let buffered = self
            .buffered(into)
            .output_len
            .map(|ceiling| ceiling.get().saturating_sub(self.total_out));

        tighter(codec.remaining_output(self.total_out), buffered)
    }

    /// The stream cap in force, narrowing the engine's own bound by the buffering fallback.
    ///
    /// The counterpart of [`Pump::remaining_output`] for concatenated streams. A buffering caller
    /// needs this bound even when the output ceiling is generous: many tiny members each pay engine
    /// setup while producing almost no output, so the output cap never trips.
    fn max_streams(&self, codec: &impl Codec, into: Destination) -> Option<u64> {
        tighter(codec.max_streams(), self.buffered(into).streams.map(NonZeroU64::get))
    }

    /// Validates the cumulative counts against the engine's own limits and the buffering ceiling.
    ///
    /// One method so the two call sites below cannot drift apart on which bounds they test. The
    /// output bound is tested in the same way as engine bounds. It uses a count that the probe
    /// byte in the step loop lets exceed the bound by one, which is what proves the stream needed
    /// more output than the bound allows rather than ending exactly at it.
    ///
    /// The stream bound needs no such test. It is enforced by narrowing
    /// [`max_streams`][Pump::max_streams], which stops the pump at the bound and refuses the *next*
    /// stream before it starts, so the count can never run past it the way output can.
    fn check_limits(&self, codec: &impl Codec, into: Destination) -> Result<()> {
        codec.check_limits(self.total_in, self.total_out, self.streams)?;

        if let Some(ceiling) = self.buffered(into).output_len
            && self.total_out > ceiling.get()
        {
            return Err(Error::output_limit_exceeded(self.total_out, ceiling.get()));
        }

        Ok(())
    }

    pub(crate) fn push(&mut self, input: BytesView) -> Result<()> {
        if !self.input.is_empty() {
            return Err(Error::invalid_state(
                "cannot push more input while previously pushed input is still pending",
            ));
        }

        match self.state {
            State::Open => {}
            State::BetweenStreams | State::AwaitingEof | State::AtStreamLimit { .. } if input.is_empty() => return Ok(()),
            State::BetweenStreams => self.state = State::Open,
            State::AwaitingEof => {
                let error = Error::corrupt_data("trailing data followed the compressed stream");
                return Err(self.fail(error));
            }
            State::AtStreamLimit { maximum } => {
                let error = Error::stream_limit_exceeded(self.streams.saturating_add(1), maximum);
                return Err(self.fail(error));
            }
            State::Flushing { .. } => {
                return Err(Error::invalid_state("cannot push more input while a flush is still pending"));
            }
            State::Finishing | State::Done => {
                return Err(Error::invalid_state("cannot push more input after end of input was signaled"));
            }
            State::Failed => {
                return Err(Error::invalid_state("cannot push more input after the codec failed"));
            }
        }

        self.input = input;
        Ok(())
    }

    pub(crate) fn flush(&mut self) -> Result<()> {
        match self.state {
            State::Open => self.state = State::Flushing { end_after: false },
            State::Flushing { end_after: false } => {}
            State::Flushing { end_after: true }
            | State::Finishing
            | State::BetweenStreams
            | State::AwaitingEof
            | State::AtStreamLimit { .. }
            | State::Done => {
                return Err(Error::invalid_state("cannot flush after end of input was signaled"));
            }
            State::Failed => {
                return Err(Error::invalid_state("cannot flush after the codec failed"));
            }
        }

        Ok(())
    }

    // Emptying this leaves every drain loop, including the crate's own `process`, asking for input
    // that will never end the stream. The mutant hangs rather than failing, so the harness records a
    // timeout instead of a verdict. No test can report this mutation.
    pub(crate) fn end_input(&mut self) {
        self.state = match self.state {
            State::Open => State::Finishing,
            State::Flushing { .. } => State::Flushing { end_after: true },
            State::BetweenStreams | State::AwaitingEof | State::AtStreamLimit { .. } => State::Done,
            State::Finishing | State::Done => self.state,
            State::Failed => State::Failed,
        };
    }

    pub(crate) fn total_in(&self) -> u64 {
        self.total_in
    }

    pub(crate) fn total_out(&self) -> u64 {
        self.total_out
    }

    fn fail(&mut self, error: Error) -> Error {
        self.state = State::Failed;
        error
    }

    /// Hands over whatever output has accumulated, if any.
    // Answering `Some(empty)` unconditionally hands every drain loop an endless supply of empty
    // chunks, so the mutant hangs rather than failing and mutation testing records a timeout
    // instead of a verdict.
    fn take_output(&mut self) -> Option<BytesView> {
        if self.output.is_empty() {
            return None;
        }

        Some(self.output.consume(self.output.len().min(self.chunk_size)))
    }

    #[expect(
        clippy::too_many_lines,
        reason = "keeping the state transitions in one loop makes their ordering and terminal paths explicit"
    )]
    pub(crate) fn pull(&mut self, codec: &mut impl Codec, into: Destination) -> Result<Output> {
        match self.state {
            State::Done => {
                if let Some(data) = self.take_output() {
                    return Ok(Output::Data(data));
                }

                return Ok(Output::Done);
            }
            State::Failed => {
                return Err(Error::invalid_state("cannot continue after a previous codec failure"));
            }
            State::BetweenStreams | State::AwaitingEof | State::AtStreamLimit { .. } if self.input.is_empty() => {
                return Ok(self.take_output().map_or(Output::NeedInput, Output::Data));
            }
            _ => {}
        }

        let mut steps = 0;
        let mut input_work = 0;

        loop {
            // Hand over a full chunk rather than growing the buffer, so the working set stays
            // bounded no matter how long the stream is.
            if self.output.len() >= self.chunk_size
                && let Some(data) = self.take_output()
            {
                return Ok(Output::Data(data));
            }

            if yields_to_the_caller(steps, input_work) {
                return Ok(self.take_output().map_or(Output::Progress, Output::Data));
            }

            // A memory provider can return more capacity than requested, so the chunk bound must
            // be applied to the slice itself rather than to the reservation. This also bounds
            // the cost of the engine's zero-fill of the uninitialized output slice.
            let budget = self.chunk_size - self.output.len();
            let pending = self.input.len();
            let input_budget = MAX_INPUT_PER_PULL - input_work;
            // Read before the borrows below, since it needs all of `self` and neither it nor
            // anything it reads changes inside the step block.
            let remaining = self.remaining_output(codec, into);
            let (step, consumed, produced, supplied, provided_output) = {
                let first = self.input.first_slice();
                let input = &first[..first.len().min(input_budget)];
                let supplied = input.len();
                let last_slice = input.len() == pending;
                let operation = match self.state {
                    State::Flushing { .. } if last_slice => Operation::Flush,
                    State::Finishing if last_slice => Operation::Finish,
                    State::Open | State::Flushing { .. } | State::Finishing => Operation::Process,
                    State::BetweenStreams | State::AwaitingEof | State::AtStreamLimit { .. } | State::Done | State::Failed => {
                        non_driving_state_reached_the_step_loop()
                    }
                };
                let engine_budget = if operation == Operation::Flush {
                    budget.max(MIN_FLUSH_OUTPUT)
                } else {
                    budget
                };
                // #[gamma::skip(cond.always_false, cond.always_true, cond.negate, relational.eq_to_ne, tag = "equivalent", reason = "Contiguous reserve on small spare tails is an allocation-coalescing optimization for flushes; all codecs produce identical output bytes regardless of which branch runs.")]
                if operation == Operation::Flush {
                    // Only require contiguity for `MIN_FLUSH_OUTPUT` so an existing spare tail
                    // larger than `MIN_FLUSH_OUTPUT` is reused instead of pushing a fresh block
                    // on every small flush.
                    // #[gamma::skip(relational.lt_to_le, tag = "equivalent", reason = "Boundary of MIN_FLUSH_OUTPUT is an internal scratch-buffer coalescing threshold and does not change compressed output bytes.")]
                    if self.output.first_unfilled_slice().len() < MIN_FLUSH_OUTPUT {
                        // Discard unusable tiny spare tail before reserving a fresh block so
                        // repeated small flushes never accumulate dead spare blocks.
                        drop(self.output.split_off_remaining(self.output.remaining_capacity()));
                        self.output.reserve_contiguous(engine_budget);
                    }
                } else {
                    self.output.reserve(engine_budget);
                }
                let spare = self.output.first_unfilled_slice();
                let unbounded_budget = usize::MAX;
                let limit_budget = remaining.map_or(unbounded_budget, |remaining| usize::try_from(remaining).unwrap_or(unbounded_budget));
                // One probe byte lets the engine prove that a stream ending exactly at the limit
                // needs no more output, while bounding any overshoot to a byte that is never
                // returned to the caller.
                let take = spare.len().min(engine_budget).min(limit_budget.max(1));
                match codec.step(input, &mut spare[..take], operation) {
                    Ok((step, consumed, produced)) => (step, consumed, produced, supplied, take),
                    Err(error) => return Err(self.fail(error)),
                }
            };

            if consumed > supplied || produced > provided_output {
                return Err(self.fail(Error::invalid_state("the compression engine reported invalid byte counts")));
            }

            self.input.advance(consumed);

            // SAFETY: the engine reported writing `produced` bytes to the front of the slice
            // returned by `first_unfilled_slice`, and the check above rejected any count past that
            // slice. `Codec::step` documents why this count is load-bearing. Every implementation
            // can be trusted to have written what it claims.
            unsafe { self.output.advance(produced) };

            self.total_in = self.total_in.saturating_add(u64::try_from(consumed).unwrap_or(
                // #[gamma::skip(expr.decrement, tag = "equivalent", reason = "The checked consumed count fits an actual input slice and usize is at most 64 bits on supported targets, so conversion to u64 never uses this fallback")]
                u64::MAX,
            ));
            self.total_out = self.total_out.saturating_add(u64::try_from(produced).unwrap_or(
                // #[gamma::skip(expr.decrement, tag = "equivalent", reason = "The checked produced count fits an actual output slice and usize is at most 64 bits on supported targets, so conversion to u64 never uses this fallback")]
                u64::MAX,
            ));
            input_work = input_work.saturating_add(consumed);
            steps += 1;

            if let Err(error) = self.check_limits(codec, into) {
                return Err(self.fail(error));
            }

            if step == Step::FlushComplete {
                self.state = match self.state {
                    State::Flushing { end_after: true } => State::Finishing,
                    State::Flushing { end_after: false } => State::Open,
                    _ => {
                        return Err(self.fail(Error::invalid_state("the compression engine completed an unrequested flush")));
                    }
                };

                if let Some(data) = self.take_output() {
                    return Ok(Output::Data(data));
                }

                if self.state == State::Open {
                    return Ok(Output::NeedInput);
                }

                continue;
            }

            if step == Step::StreamEnd {
                self.streams = self.streams.saturating_add(1);
                if let Err(error) = self.check_limits(codec, into) {
                    return Err(self.fail(error));
                }

                let end_of_input = self.state == State::Finishing;
                let stream_end = match codec.stream_ended() {
                    Ok(stream_end) => stream_end,
                    Err(error) => return Err(self.fail(error)),
                };

                // One read of the codec's stream cap, already narrowed to "and we are at it", so the
                // three arms below cannot drift apart on how the limit is tested and none of them
                // has to re-open the `Option` it just matched on.
                let stream_limit = self.max_streams(codec, into).filter(|maximum| self.streams >= *maximum);

                // Paired with the state so the match below stays exhaustive over exactly the
                // states this match can actually produce, with no catch-all for a state this
                // engine step can never reach.
                let (new_state, continuation) = match stream_end {
                    StreamEnd::Complete => (State::Done, StreamContinuation::Done),
                    StreamEnd::AwaitEof if !self.input.is_empty() => {
                        return Err(self.fail(Error::corrupt_data("trailing data followed the compressed stream")));
                    }
                    StreamEnd::AwaitEof if end_of_input => (State::Done, StreamContinuation::Done),
                    StreamEnd::AwaitEof => (State::AwaitingEof, StreamContinuation::NeedInput),
                    StreamEnd::NextStream
                        if let Some(maximum) = stream_limit
                            && !self.input.is_empty() =>
                    {
                        return Err(self.fail(Error::stream_limit_exceeded(self.streams.saturating_add(1), maximum)));
                    }
                    StreamEnd::NextStream if stream_limit.is_some() && end_of_input => (State::Done, StreamContinuation::Done),
                    StreamEnd::NextStream if let Some(maximum) = stream_limit => {
                        (State::AtStreamLimit { maximum }, StreamContinuation::NeedInput)
                    }
                    StreamEnd::NextStream if !self.input.is_empty() && end_of_input => (State::Finishing, StreamContinuation::Loop),
                    StreamEnd::NextStream if !self.input.is_empty() => (State::Open, StreamContinuation::Loop),
                    StreamEnd::NextStream if end_of_input => (State::Done, StreamContinuation::Done),
                    StreamEnd::NextStream => (State::BetweenStreams, StreamContinuation::NeedInput),
                };

                self.state = new_state;

                if let Some(data) = self.take_output() {
                    return Ok(Output::Data(data));
                }

                return Ok(match continuation {
                    StreamContinuation::Done => Output::Done,
                    StreamContinuation::Loop => continue,
                    StreamContinuation::NeedInput => Output::NeedInput,
                });
            }

            if made_no_progress(consumed, produced) {
                if self.state == State::Finishing {
                    // Reaching here means the codec wants more input and there is none: the stream
                    // ended earlier than its own framing promised. Whether an earlier member
                    // completed says nothing about that, and data the codec knows to be malformed
                    // has already failed through its own error path.
                    return Err(self.fail(Error::unexpected_end_of_stream()));
                }

                if self.input.is_empty() && self.state == State::Open {
                    return Ok(self.take_output().map_or(Output::NeedInput, Output::Data));
                }

                return Err(self.fail(Error::invalid_state("the compression engine could not make progress")));
            }
        }
    }
}

/// `Pump::pull` returns before entering the step loop for every state that does not drive the
/// engine (`Done`, `Failed`, and, whenever no input is pending, `BetweenStreams`, `AwaitingEof`,
/// and `AtStreamLimit`). `push` never leaves input pending for the latter three otherwise. The
/// step loop can only ever run in `Open`, `Flushing`, or `Finishing` when driven through the
/// public API. Exercised directly by a white-box test that violates the invariant through private
/// field access, so no coverage exclusion is needed here.
#[cold]
fn non_driving_state_reached_the_step_loop() -> ! {
    unreachable!("non-driving states return before stepping")
}

#[cfg_attr(coverage_nightly, coverage(off))]
#[cfg(test)]
mod tests {
    #[test]
    fn step_output_budgets_and_flush_return() {
        struct ObservesBudget {
            calls: Vec<(Operation, usize)>,
        }
        // SAFETY: this fixture writes and reports no output bytes.
        unsafe impl Codec for ObservesBudget {
            fn step(&mut self, input: &[u8], output: &mut [MaybeUninit<u8>], operation: Operation) -> Result<(Step, usize, usize)> {
                self.calls.push((operation, output.len()));
                Ok((
                    if operation == Operation::Flush {
                        Step::FlushComplete
                    } else {
                        Step::Continue
                    },
                    input.len(),
                    0,
                ))
            }
        }
        let mut codec = ObservesBudget { calls: Vec::new() };
        let mut pump = Pump::new(MEMORY.clone(), chunk(3));
        assert!(pump.pull(&mut codec, Destination::Stream).unwrap().is_need_input());
        assert_eq!(codec.calls, [(Operation::Process, 3)]);
        codec.calls.clear();
        pump.flush().unwrap();
        assert!(pump.pull(&mut codec, Destination::Stream).unwrap().is_need_input());
        assert_eq!(codec.calls, [(Operation::Flush, 7)]);
    }

    #[test]
    fn consumed_overreport_is_rejected_before_advancing_input() {
        struct Overconsumes;
        // SAFETY: the invalid input count does not claim any initialized output or access memory.
        unsafe impl Codec for Overconsumes {
            fn step(&mut self, input: &[u8], _output: &mut [MaybeUninit<u8>], _operation: Operation) -> Result<(Step, usize, usize)> {
                Ok((Step::Continue, input.len() + 1, 0))
            }
        }
        let mut pump = Pump::new(MEMORY.clone(), chunk(3));
        pump.push(view(b"x")).unwrap();
        let error = pump.pull(&mut Overconsumes, Destination::Stream).unwrap_err();
        assert_eq!(error.to_string(), "the compression engine reported invalid byte counts");
        assert_eq!(pump.total_in(), 0);
    }

    use super::*;
    use crate::testing::{MEMORY, chunk, view};

    #[derive(Debug)]
    struct SpuriousFlush;

    // SAFETY: this fixture reports no consumed or written bytes.
    unsafe impl Codec for SpuriousFlush {
        fn step(&mut self, _input: &[u8], _output: &mut [MaybeUninit<u8>], _operation: Operation) -> Result<(Step, usize, usize)> {
            Ok((Step::FlushComplete, 0, 0))
        }
    }

    #[derive(Debug)]
    struct Stalled;

    // SAFETY: this fixture reports no consumed or written bytes.
    unsafe impl Codec for Stalled {
        fn step(&mut self, _input: &[u8], _output: &mut [MaybeUninit<u8>], _operation: Operation) -> Result<(Step, usize, usize)> {
            Ok((Step::Continue, 0, 0))
        }
    }

    #[test]
    fn pump_protocol_error_diagnostics_and_flushing_stall() {
        let mut pump = Pump::new(MEMORY.clone(), chunk(64));
        pump.push(view(b"input")).unwrap();
        assert_eq!(
            pump.pull(&mut Overreports, Destination::Stream).unwrap_err().to_string(),
            "the compression engine reported invalid byte counts"
        );
        assert_eq!(pump.total_out(), 0);
        let mut pump = Pump::new(MEMORY.clone(), chunk(3));
        assert_eq!(
            pump.pull(&mut SpuriousFlush, Destination::Stream).unwrap_err().to_string(),
            "the compression engine completed an unrequested flush"
        );
        let mut pump = Pump::new(MEMORY.clone(), chunk(3));
        pump.push(view(b"input")).unwrap();
        assert_eq!(
            pump.pull(&mut Stalled, Destination::Stream).unwrap_err().to_string(),
            "the compression engine could not make progress"
        );
        let mut pump = Pump::new(MEMORY.clone(), chunk(3));
        pump.flush().unwrap();
        assert_eq!(
            pump.pull(&mut Stalled, Destination::Stream).unwrap_err().to_string(),
            "the compression engine could not make progress"
        );
    }

    #[test]
    fn pump_state_errors_and_flush_completion() {
        let memory = || MEMORY.clone();
        let mut maximum = ceiling(Pump::new(memory(), chunk(3)), u64::MAX);
        maximum.push(view(b"ab")).unwrap();
        maximum.end_input();
        assert_eq!(
            drain(&mut maximum, &mut Passthrough::default(), Destination::Buffer).unwrap(),
            b"ab"
        );
        let mut pump = Pump::new(memory(), chunk(3));
        let mut codec = Passthrough::default();
        pump.push(view(b"ab")).unwrap();
        assert_eq!(
            pump.push(view(b"c")).unwrap_err().to_string(),
            "cannot push more input while previously pushed input is still pending"
        );
        assert_eq!(
            pump.pull(&mut codec, Destination::Stream).unwrap().into_data().unwrap().to_vec(),
            b"ab"
        );
        pump.flush().unwrap();
        assert_eq!(
            pump.push(view(b"c")).unwrap_err().to_string(),
            "cannot push more input while a flush is still pending"
        );
        assert!(pump.pull(&mut codec, Destination::Stream).unwrap().is_need_input());
        pump.push(view(b"c")).unwrap();
        pump.end_input();
        assert_eq!(drain(&mut pump, &mut codec, Destination::Stream).unwrap(), b"c");
        assert_eq!(
            pump.push(view(b"d")).unwrap_err().to_string(),
            "cannot push more input after end of input was signaled"
        );
        assert_eq!(
            pump.flush().unwrap_err().to_string(),
            "cannot flush after end of input was signaled"
        );
        assert_eq!(pump.total_in(), 3);
        assert_eq!(pump.total_out(), 3);

        let mut failed = Pump::new(memory(), chunk(3));
        failed.state = State::Failed;
        assert_eq!(
            failed.push(view(b"x")).unwrap_err().to_string(),
            "cannot push more input after the codec failed"
        );
        assert_eq!(failed.flush().unwrap_err().to_string(), "cannot flush after the codec failed");
        assert_eq!(
            failed.pull(&mut codec, Destination::Stream).unwrap_err().to_string(),
            "cannot continue after a previous codec failure"
        );
        let mut eof = Pump::new(memory(), chunk(3));
        eof.state = State::AwaitingEof;
        eof.push(view(b"")).unwrap();
        assert_eq!(
            eof.push(view(b"x")).unwrap_err().to_string(),
            "trailing data followed the compressed stream"
        );
        let mut capped = Pump::new(memory(), chunk(3));
        capped.streams = 2;
        capped.state = State::AtStreamLimit { maximum: 2 };
        capped.push(view(b"")).unwrap();
        assert_eq!(
            capped.push(view(b"x")).unwrap_err().to_string(),
            "decoded stream count reached 3, exceeding the limit of 2"
        );
    }

    /// An engine that copies input to output verbatim, so tests can isolate pump behavior.
    #[derive(Debug, Default)]
    struct Passthrough {
        ended: bool,
    }

    // SAFETY: this fixture reports only what it wrote into the slice, which is usually nothing at all.

    unsafe impl Codec for Passthrough {
        fn step(&mut self, input: &[u8], output: &mut [MaybeUninit<u8>], operation: Operation) -> Result<(Step, usize, usize)> {
            let count = input.len().min(output.len());
            for (slot, byte) in output.iter_mut().zip(input.iter().take(count)) {
                slot.write(*byte);
            }

            if operation == Operation::Finish && count == input.len() {
                self.ended = true;
                return Ok((Step::StreamEnd, count, count));
            }

            if operation == Operation::Flush && count == input.len() {
                return Ok((Step::FlushComplete, count, count));
            }

            Ok((Step::Continue, count, count))
        }
    }

    #[test]
    fn reports_need_input_when_empty() {
        let mut pump = Pump::new(MEMORY.clone(), chunk(64));
        let output = pump.pull(&mut Passthrough::default(), Destination::Stream).unwrap();

        assert!(output.is_need_input());
    }

    #[test]
    fn round_trips_data_through_the_codec() {
        let mut pump = Pump::new(MEMORY.clone(), chunk(64));
        pump.push(view(b"hello world")).unwrap();

        let data = pump
            .pull(&mut Passthrough::default(), Destination::Stream)
            .unwrap()
            .into_data()
            .unwrap();

        assert_eq!(data.to_vec(), b"hello world".to_vec());
        assert_eq!(pump.total_in(), 11);
        assert_eq!(pump.total_out(), 11);
    }

    #[test]
    fn bounds_each_chunk_to_the_configured_size() {
        let mut pump = Pump::new(MEMORY.clone(), chunk(4));
        pump.push(view(b"abcdefghij")).unwrap();

        let data = pump
            .pull(&mut Passthrough::default(), Destination::Stream)
            .unwrap()
            .into_data()
            .unwrap();

        assert!(data.len() <= 8, "chunk was {} bytes, expected it near 4", data.len());
    }

    #[test]
    fn a_single_step_never_gets_more_room_than_the_chunk_has_left() {
        // Writes only 2 bytes on the first call, regardless of how much output room is offered,
        // then greedily fills the entire offered slice on every later call. A budget computed as
        // `chunk_size + output.len()` instead of `chunk_size - output.len()` can give this
        // codec more than the chunk has left on the second call, overrunning `chunk_size`.
        #[derive(Debug, Default)]
        struct PartialThenGreedy {
            calls: u32,
        }

        // SAFETY: this fixture reports only what it wrote into the slice, which is usually nothing at all.

        unsafe impl Codec for PartialThenGreedy {
            fn step(&mut self, input: &[u8], output: &mut [MaybeUninit<u8>], _operation: Operation) -> Result<(Step, usize, usize)> {
                self.calls += 1;
                let produced = if self.calls == 1 { output.len().min(2) } else { output.len() };
                for byte in &mut output[..produced] {
                    byte.write(0);
                }
                Ok((Step::Continue, 1.min(input.len()), produced))
            }
        }

        let mut pump = Pump::new(MEMORY.clone(), chunk(10));
        pump.push(view(&[0_u8; 10])).unwrap();

        let data = pump
            .pull(&mut PartialThenGreedy::default(), Destination::Stream)
            .unwrap()
            .into_data()
            .unwrap();

        // `take_output` itself caps a returned chunk at `chunk_size`, so a step that was handed
        // too much room does not appear in `data.len()`. It appears as extra bytes recorded in
        // `total_out` that this pull was never entitled to produce.
        assert!(data.len() <= 10, "a returned chunk must never exceed the configured chunk size");
        assert_eq!(
            pump.total_out(),
            10,
            "a step must never be handed more room than the chunk still has left"
        );
    }

    #[test]
    fn a_single_pull_never_takes_more_engine_steps_than_its_cap_allows() {
        // Echoes 1 byte of input to 1 byte of output per call, so input and output grow at
        // identical, easily predictable rates. With a chunk size larger than
        // `MAX_STEPS_PER_PULL`, the step count is the only thing that can end this pull before
        // the output buffer fills, so a mutant that stops incrementing `steps` lets this
        // single pull keep stepping until the chunk fills instead of stopping at the step cap.
        #[derive(Debug, Default)]
        struct OneByteEcho;

        // SAFETY: this fixture reports only what it wrote into the slice, which is usually nothing at all.

        unsafe impl Codec for OneByteEcho {
            fn step(&mut self, input: &[u8], output: &mut [MaybeUninit<u8>], _operation: Operation) -> Result<(Step, usize, usize)> {
                let consumed = input.len().min(1);
                if consumed == 1 {
                    output[0].write(input[0]);
                }
                Ok((Step::Continue, consumed, consumed))
            }
        }

        let mut pump = Pump::new(MEMORY.clone(), chunk(100));
        pump.push(view(&[0_u8; 150])).unwrap();

        let output = pump.pull(&mut OneByteEcho, Destination::Stream).unwrap();
        assert!(output.is_data());
        assert_eq!(
            pump.total_in(),
            64,
            "a single pull must stop after MAX_STEPS_PER_PULL engine steps, not fill the whole chunk"
        );
    }

    #[test]
    fn bounds_input_work_and_reports_progress() {
        #[derive(Debug)]
        struct SilentConsumer;

        // SAFETY: this fixture reports only what it wrote into the slice, which is usually nothing at all.

        unsafe impl Codec for SilentConsumer {
            fn step(&mut self, input: &[u8], _output: &mut [MaybeUninit<u8>], _operation: Operation) -> Result<(Step, usize, usize)> {
                Ok((Step::Continue, input.len(), 0))
            }
        }

        // Hardcoded literals (rather than `MAX_INPUT_PER_PULL`) so this test actually pins the
        // budget's numeric value instead of trivially matching whatever the constant is set to.
        let mut pump = Pump::new(MEMORY.clone(), chunk(64));
        pump.push(view(&vec![0_u8; 1_048_577])).unwrap();

        assert!(pump.pull(&mut SilentConsumer, Destination::Stream).unwrap().is_progress());
        assert_eq!(
            pump.total_in(),
            1_048_576,
            "a single pull must stop at exactly one mebibyte of input"
        );
    }

    #[test]
    fn a_single_step_never_gets_more_input_than_the_pull_has_left() {
        // Consumes only 3 bytes on the first call, regardless of how much input is offered, then
        // greedily consumes everything offered on every later call. The pushed input is backed
        // by a single 2,000,000-byte memory block, so `first_slice()` always returns the entire
        // remaining input as one contiguous slice: the per-pull input budget, not a memory-block
        // boundary, is the only thing that can ever limit how much a later call is offered. A
        // budget computed as `MAX_INPUT_PER_PULL + input_work` (instead of
        // `MAX_INPUT_PER_PULL - input_work`) lets this codec consume more than one mebibyte
        // in a single pull.
        #[derive(Debug, Default)]
        struct SmallFirstThenGreedy {
            calls: u32,
        }

        // SAFETY: this fixture reports only what it wrote into the slice, which is usually nothing at all.

        unsafe impl Codec for SmallFirstThenGreedy {
            fn step(&mut self, input: &[u8], _output: &mut [MaybeUninit<u8>], _operation: Operation) -> Result<(Step, usize, usize)> {
                self.calls += 1;
                let consumed = if self.calls == 1 { input.len().min(3) } else { input.len() };
                Ok((Step::Continue, consumed, 0))
            }
        }

        let mut pump = Pump::new(MEMORY.clone(), chunk(64));
        pump.push(BytesView::from(vec![0_u8; 1_048_578])).unwrap();

        assert!(
            pump.pull(&mut SmallFirstThenGreedy::default(), Destination::Stream)
                .unwrap()
                .is_progress()
        );
        assert_eq!(
            pump.total_in(),
            1_048_576,
            "a single pull must not consume more than one mebibyte of input"
        );
    }

    #[test]
    fn flush_returns_to_the_open_state() {
        let mut pump = Pump::new(MEMORY.clone(), chunk(64));
        pump.push(view(b"flush me")).unwrap();
        pump.flush().unwrap();

        let mut codec = Passthrough::default();
        assert_eq!(
            pump.pull(&mut codec, Destination::Stream).unwrap().into_data().unwrap().to_vec(),
            b"flush me".to_vec()
        );
        assert!(pump.pull(&mut codec, Destination::Stream).unwrap().is_need_input());
        pump.push(view(b"more")).unwrap();
    }

    #[test]
    fn flush_is_idempotent_while_still_pending() {
        let mut pump = Pump::new(MEMORY.clone(), chunk(64));
        pump.flush().unwrap();
        pump.flush().unwrap();

        assert!(pump.pull(&mut Passthrough::default(), Destination::Stream).unwrap().is_need_input());
    }

    #[test]
    fn empty_flush_completes_without_output() {
        let mut pump = Pump::new(MEMORY.clone(), chunk(64));
        pump.flush().unwrap();

        assert!(pump.pull(&mut Passthrough::default(), Destination::Stream).unwrap().is_need_input());
        pump.flush().unwrap();
    }

    #[test]
    fn flush_with_queued_end_input_continues_to_finishing() {
        let mut pump = Pump::new(MEMORY.clone(), chunk(64));
        pump.flush().unwrap();
        pump.end_input();

        assert!(pump.pull(&mut Passthrough::default(), Destination::Stream).unwrap().is_done());
    }

    #[test]
    fn drains_leftover_output_across_multiple_pulls_after_done() {
        /// Reports `StreamEnd` on a `Flush` step and writes as much output as the flush's minimum
        /// output budget allows, so the produced output can outgrow a small chunk size.
        #[derive(Debug)]
        struct FlushSizedStreamEnd;

        // SAFETY: this fixture reports only what it wrote into the slice, which is usually nothing at all.

        unsafe impl Codec for FlushSizedStreamEnd {
            fn step(&mut self, input: &[u8], output: &mut [MaybeUninit<u8>], operation: Operation) -> Result<(Step, usize, usize)> {
                assert_eq!(
                    operation,
                    Operation::Flush,
                    "the pump only offers a flush-sized budget while flushing"
                );

                for slot in output.iter_mut() {
                    slot.write(0);
                }

                Ok((Step::StreamEnd, input.len(), output.len()))
            }
        }

        let mut pump = Pump::new(MEMORY.clone(), chunk(4));
        pump.push(view(b"x")).unwrap();
        pump.flush().unwrap();

        let mut codec = FlushSizedStreamEnd;
        let first = pump.pull(&mut codec, Destination::Stream).unwrap().into_data().unwrap();
        assert_eq!(first.len(), 4, "the first pull hands over exactly one chunk");

        let second = pump.pull(&mut codec, Destination::Stream).unwrap().into_data().unwrap();
        assert!(!second.is_empty(), "the remainder must still be delivered");

        assert!(pump.pull(&mut codec, Destination::Stream).unwrap().is_done());
    }

    #[test]
    fn rejects_input_and_final_flush_while_flushing() {
        let mut pump = Pump::new(MEMORY.clone(), chunk(64));
        pump.flush().unwrap();

        assert!(pump.push(view(b"late")).unwrap_err().is_invalid_state());
        pump.end_input();
        assert!(pump.flush().unwrap_err().is_invalid_state());
    }

    #[test]
    fn failed_codecs_reject_every_later_operation() {
        #[derive(Debug)]
        struct Fails;

        // SAFETY: this fixture reports only what it wrote into the slice, which is usually nothing at all.

        unsafe impl Codec for Fails {
            fn step(&mut self, _input: &[u8], _output: &mut [MaybeUninit<u8>], _operation: Operation) -> Result<(Step, usize, usize)> {
                Err(Error::corrupt_data("failed"))
            }
        }

        let mut pump = Pump::new(MEMORY.clone(), chunk(64));
        assert!(pump.pull(&mut Fails, Destination::Stream).unwrap_err().is_corrupt_data());
        pump.end_input();

        assert!(pump.push(view(b"late")).unwrap_err().is_invalid_state());
        assert!(pump.flush().unwrap_err().is_invalid_state());
        assert!(pump.pull(&mut Fails, Destination::Stream).unwrap_err().is_invalid_state());
    }

    #[test]
    fn rejects_an_unrequested_flush_completion() {
        let mut pump = Pump::new(MEMORY.clone(), chunk(64));
        assert!(pump.pull(&mut SpuriousFlush, Destination::Stream).unwrap_err().is_invalid_state());
    }

    #[test]
    fn propagates_stream_end_hook_failures() {
        #[derive(Debug)]
        struct BadEnd;

        // SAFETY: this fixture reports only what it wrote into the slice, which is usually nothing at all.

        unsafe impl Codec for BadEnd {
            fn step(&mut self, input: &[u8], _output: &mut [MaybeUninit<u8>], _operation: Operation) -> Result<(Step, usize, usize)> {
                Ok((Step::StreamEnd, input.len(), 0))
            }

            fn stream_ended(&mut self) -> Result<StreamEnd> {
                Err(Error::invalid_state("cannot reset"))
            }
        }

        let mut pump = Pump::new(MEMORY.clone(), chunk(64));
        pump.push(view(b"input")).unwrap();
        assert!(pump.pull(&mut BadEnd, Destination::Stream).unwrap_err().is_invalid_state());
    }

    #[test]
    fn await_eof_completes_when_end_was_already_signaled() {
        #[derive(Debug)]
        struct StrictEnd;

        // SAFETY: this fixture reports only what it wrote into the slice, which is usually nothing at all.

        unsafe impl Codec for StrictEnd {
            fn step(&mut self, input: &[u8], _output: &mut [MaybeUninit<u8>], _operation: Operation) -> Result<(Step, usize, usize)> {
                Ok((Step::StreamEnd, input.len(), 0))
            }

            fn stream_ended(&mut self) -> Result<StreamEnd> {
                Ok(StreamEnd::AwaitEof)
            }
        }

        let mut pump = Pump::new(MEMORY.clone(), chunk(64));
        pump.push(view(b"input")).unwrap();
        pump.end_input();

        assert!(pump.pull(&mut StrictEnd, Destination::Stream).unwrap().is_done());
    }

    #[test]
    fn a_recyclable_codec_waits_between_streams_by_default() {
        /// Reports `NextStream` and relies on the `Codec` trait's default `max_streams` (no
        /// limit) and default `check_limits` (always ok), so the pump waits between streams.
        #[derive(Debug)]
        struct Recyclable;

        // SAFETY: this fixture reports only what it wrote into the slice, which is usually nothing at all.

        unsafe impl Codec for Recyclable {
            fn step(&mut self, input: &[u8], _output: &mut [MaybeUninit<u8>], _operation: Operation) -> Result<(Step, usize, usize)> {
                Ok((Step::StreamEnd, input.len(), 0))
            }

            fn stream_ended(&mut self) -> Result<StreamEnd> {
                Ok(StreamEnd::NextStream)
            }
        }

        let mut pump = Pump::new(MEMORY.clone(), chunk(64));
        pump.push(view(b"member")).unwrap();

        assert!(pump.pull(&mut Recyclable, Destination::Stream).unwrap().is_need_input());

        // A real `Some(n)` limit puts the pump in `State::AtStreamLimit` here. The next `push`
        // fails with `stream_limit_exceeded`. Success proves the default is
        // genuinely unbounded (`None`), not merely a limit this test happens not to reach.
        pump.push(view(b"second member")).unwrap();
        assert!(pump.pull(&mut Recyclable, Destination::Stream).unwrap().is_need_input());
    }

    #[test]
    fn a_stream_end_with_more_input_already_pending_loops_without_waiting() {
        // Consumes at most 5 bytes per call and always reports `NextStream`. Pushing two
        // 5-byte members back to back in a single `push`, with no `end_input`, means the second
        // member's bytes are already pending the instant the first stream ends. The pump must
        // keep looping internally (`State::Open`) to drive the already-available next stream
        // rather than surfacing `NeedInput` for data that never needed a caller round trip. A
        // mutant that disables this guard stops after the first member instead.
        #[derive(Debug)]
        struct FixedFrame;

        // SAFETY: this fixture reports only what it wrote into the slice, which is usually nothing at all.

        unsafe impl Codec for FixedFrame {
            fn step(&mut self, input: &[u8], _output: &mut [MaybeUninit<u8>], _operation: Operation) -> Result<(Step, usize, usize)> {
                Ok((Step::StreamEnd, input.len().min(5), 0))
            }

            fn stream_ended(&mut self) -> Result<StreamEnd> {
                Ok(StreamEnd::NextStream)
            }
        }

        let mut pump = Pump::new(MEMORY.clone(), chunk(64));
        pump.push(view(b"firstsecond")).unwrap();

        assert!(pump.pull(&mut FixedFrame, Destination::Stream).unwrap().is_need_input());
        assert_eq!(
            pump.total_in(),
            11,
            "a single pull must drive every already-pending stream instead of stopping early"
        );
    }

    #[test]
    fn reaching_the_stream_limit_exactly_at_end_of_input_completes() {
        /// Reports `NextStream` but caps at a single stream, so reaching the limit right as the
        /// caller signals end of input completes the pump instead of returning an error or waiting.
        #[derive(Debug)]
        struct StreamLimited;

        // SAFETY: this fixture reports only what it wrote into the slice, which is usually nothing at all.

        unsafe impl Codec for StreamLimited {
            fn step(&mut self, input: &[u8], _output: &mut [MaybeUninit<u8>], _operation: Operation) -> Result<(Step, usize, usize)> {
                Ok((Step::StreamEnd, input.len(), 0))
            }

            fn stream_ended(&mut self) -> Result<StreamEnd> {
                Ok(StreamEnd::NextStream)
            }

            fn max_streams(&self) -> Option<u64> {
                Some(1)
            }
        }

        let mut pump = Pump::new(MEMORY.clone(), chunk(64));
        pump.push(view(b"member")).unwrap();
        pump.end_input();

        assert!(pump.pull(&mut StreamLimited, Destination::Stream).unwrap().is_done());
    }

    #[test]
    fn check_limits_is_reevaluated_immediately_after_a_stream_ends() {
        /// Rejects every check once at least one stream has completed, so the limit check the
        /// pump repeats right after incrementing the stream count is what catches the failure.
        #[derive(Debug)]
        struct RejectsAnotherStream;

        // SAFETY: this fixture reports only what it wrote into the slice, which is usually nothing at all.

        unsafe impl Codec for RejectsAnotherStream {
            fn step(&mut self, input: &[u8], _output: &mut [MaybeUninit<u8>], _operation: Operation) -> Result<(Step, usize, usize)> {
                Ok((Step::StreamEnd, input.len(), 0))
            }

            fn check_limits(&self, _total_in: u64, _total_out: u64, streams: u64) -> Result<()> {
                if streams > 0 {
                    return Err(Error::stream_limit_exceeded(streams, 0));
                }

                Ok(())
            }
        }

        let mut pump = Pump::new(MEMORY.clone(), chunk(64));
        pump.push(view(b"member")).unwrap();

        let error = pump.pull(&mut RejectsAnotherStream, Destination::Stream).unwrap_err();
        assert!(error.is_limit_exceeded());
    }

    #[test]
    fn violating_the_input_invariant_panics_before_stepping() {
        let mut pump = Pump::new(MEMORY.clone(), chunk(64)); // Bypass the public API (which never leaves input pending in a non-driving state) to
        // exercise the engine's internal defensive check directly.
        pump.input = view(b"stray input");
        pump.state = State::BetweenStreams;

        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = pump.pull(&mut Passthrough::default(), Destination::Stream);
        }));

        assert!(
            panicked.is_err(),
            "a non-driving state with pending input must never reach the step loop"
        );
    }

    #[test]
    fn no_progress_with_pending_input_is_terminal() {
        let mut pump = Pump::new(MEMORY.clone(), chunk(64));
        pump.push(view(b"input")).unwrap();

        assert!(pump.pull(&mut Stalled, Destination::Stream).unwrap_err().is_invalid_state());
    }

    #[test]
    fn rejects_a_second_push_while_input_is_pending() {
        let mut pump = Pump::new(MEMORY.clone(), chunk(64));
        pump.push(view(b"first")).unwrap();

        let error = pump.push(view(b"second")).unwrap_err();
        assert!(error.is_invalid_state());
    }

    #[test]
    fn rejects_push_after_end_input() {
        let mut pump = Pump::new(MEMORY.clone(), chunk(64));
        pump.end_input();

        let error = pump.push(view(b"late")).unwrap_err();
        assert!(error.is_invalid_state());
    }

    #[test]
    fn end_input_is_idempotent() {
        let mut pump = Pump::new(MEMORY.clone(), chunk(64));
        pump.end_input();
        pump.end_input();

        let output = pump.pull(&mut Passthrough::default(), Destination::Stream).unwrap();
        assert!(output.is_done());
    }

    #[test]
    fn reports_done_after_the_stream_ends() {
        let mut pump = Pump::new(MEMORY.clone(), chunk(64));
        pump.push(view(b"tail")).unwrap();
        pump.end_input();

        let mut codec = Passthrough::default();
        let data = pump.pull(&mut codec, Destination::Stream).unwrap().into_data().unwrap();
        assert_eq!(data.to_vec(), b"tail".to_vec());

        assert!(pump.pull(&mut codec, Destination::Stream).unwrap().is_done());
        assert!(pump.pull(&mut codec, Destination::Stream).unwrap().is_done());
    }

    #[test]
    fn reports_truncation_when_the_codec_never_ends() {
        /// Consumes input but never reports `StreamEnd`, imitating a truncated container.
        #[derive(Debug)]
        struct NeverEnds;

        // SAFETY: this fixture reports only what it wrote into the slice, which is usually nothing at all.

        unsafe impl Codec for NeverEnds {
            fn step(&mut self, _input: &[u8], _output: &mut [MaybeUninit<u8>], _operation: Operation) -> Result<(Step, usize, usize)> {
                Ok((Step::Continue, 0, 0))
            }
        }

        let mut pump = Pump::new(MEMORY.clone(), chunk(64));
        pump.end_input();

        let error = pump.pull(&mut NeverEnds, Destination::Stream).unwrap_err();
        assert!(error.is_unexpected_end_of_stream());
    }

    #[test]
    fn propagates_limit_failures() {
        /// Produces output without consuming input, and rejects it via `check_limits`.
        #[derive(Debug)]
        struct Expanding;

        // SAFETY: this fixture reports only what it wrote into the slice, which is usually nothing at all.

        unsafe impl Codec for Expanding {
            fn step(&mut self, _input: &[u8], output: &mut [MaybeUninit<u8>], _operation: Operation) -> Result<(Step, usize, usize)> {
                for slot in output.iter_mut() {
                    slot.write(0);
                }

                Ok((Step::Continue, 0, output.len()))
            }

            fn check_limits(&self, _total_in: u64, total_out: u64, _streams: u64) -> Result<()> {
                Err(Error::output_limit_exceeded(total_out, 0))
            }
        }

        let mut pump = Pump::new(MEMORY.clone(), chunk(64));
        pump.push(view(b"seed")).unwrap();

        let error = pump.pull(&mut Expanding, Destination::Stream).unwrap_err();
        assert!(error.is_limit_exceeded());
    }

    #[derive(Debug)]
    struct Overreports;

    // SAFETY: this fixture over-reports on purpose. It writes one byte and claims
    // `output.len() + 1`. The test below drives this exact case. Soundness does not
    // rest on this impl: `Pump::pull` rejects `produced > provided_output` before it reaches
    // `advance`, and the assertion on `total_out` is what proves the uninitialized tail is
    // never handed out.

    unsafe impl Codec for Overreports {
        fn step(&mut self, _input: &[u8], output: &mut [MaybeUninit<u8>], _operation: Operation) -> Result<(Step, usize, usize)> {
            output[0].write(0);
            Ok((Step::Continue, 0, output.len() + 1))
        }

        fn remaining_output(&self, _total_out: u64) -> Option<u64> {
            Some(0)
        }
    }

    #[test]
    fn rejects_output_counts_beyond_the_provided_slice() {
        let mut pump = Pump::new(MEMORY.clone(), chunk(64));
        pump.push(view(b"input")).unwrap();

        let error = pump.pull(&mut Overreports, Destination::Stream).unwrap_err();
        assert!(error.is_invalid_state(), "got {error}");
        assert_eq!(pump.total_out(), 0, "uninitialized bytes must never be advanced");
    }

    /// Drains a pump to completion the way a caller that accumulates the whole result does.
    fn drain(pump: &mut Pump, codec: &mut impl Codec, into: Destination) -> Result<Vec<u8>> {
        let mut collected = Vec::new();
        loop {
            match pump.pull(codec, into)? {
                Output::Data(data) => collected.extend_from_slice(&data.to_vec()),
                Output::Progress => {}
                Output::Done => return Ok(collected),
                Output::NeedInput => panic!("input was ended, so the pump must not ask for more"),
            }
        }
    }

    fn ceiling(pump: Pump, bytes: u64) -> Pump {
        pump.with_buffered_fallbacks(BufferedFallbacks {
            output_len: Some(NonZeroU64::new(bytes).unwrap()),
            streams: None,
        })
    }

    fn stream_cap(pump: Pump, streams: u64) -> Pump {
        pump.with_buffered_fallbacks(BufferedFallbacks {
            output_len: None,
            streams: Some(NonZeroU64::new(streams).unwrap()),
        })
    }

    #[test]
    fn the_buffering_ceiling_rejects_output_past_the_bound() {
        let mut pump = ceiling(Pump::new(MEMORY.clone(), chunk(64)), 4);
        pump.push(view(b"too much")).unwrap();
        pump.end_input();

        let error = drain(&mut pump, &mut Passthrough::default(), Destination::Buffer).unwrap_err();
        assert!(error.is_limit_exceeded(), "got {error}");
        assert_eq!(pump.total_out(), 5, "the probe byte is the only overshoot the bound allows");
    }

    #[test]
    fn the_buffering_ceiling_does_not_bound_a_streaming_destination() {
        // The same pump and the same over-long input as above: only the destination differs, which
        // is what makes this the proof that the ceiling is not a property of the engine's config.
        let mut pump = ceiling(Pump::new(MEMORY.clone(), chunk(64)), 4);
        pump.push(view(b"too much")).unwrap();
        pump.end_input();

        let output = drain(&mut pump, &mut Passthrough::default(), Destination::Stream).unwrap();
        assert_eq!(output, b"too much".to_vec());
    }

    #[test]
    fn the_buffering_ceiling_admits_output_ending_exactly_at_the_bound() {
        let mut pump = ceiling(Pump::new(MEMORY.clone(), chunk(64)), 8);
        pump.push(view(b"exactly!")).unwrap();
        pump.end_input();

        let output = drain(&mut pump, &mut Passthrough::default(), Destination::Buffer).unwrap();
        assert_eq!(output, b"exactly!".to_vec());
    }

    /// Reports `NextStream` and declares no stream bound of its own, consuming its input and
    /// producing nothing. A stream cap covers this case because an output ceiling never trips.
    #[derive(Debug)]
    struct Members;

    // SAFETY: this fixture never writes to the slice and reports producing nothing.

    unsafe impl Codec for Members {
        fn step(&mut self, input: &[u8], _output: &mut [MaybeUninit<u8>], _operation: Operation) -> Result<(Step, usize, usize)> {
            Ok((Step::StreamEnd, input.len(), 0))
        }

        fn stream_ended(&mut self) -> Result<StreamEnd> {
            Ok(StreamEnd::NextStream)
        }
    }

    /// Feeds `count` one-member pushes, returning the first error.
    fn feed_members(pump: &mut Pump, count: usize, into: Destination) -> Result<()> {
        for _ in 0..count {
            pump.push(view(b"member"))?;
            pump.pull(&mut Members, into)?;
        }

        Ok(())
    }

    #[test]
    fn the_buffered_stream_cap_rejects_more_members_than_the_bound() {
        let mut pump = stream_cap(Pump::new(MEMORY.clone(), chunk(64)), 2);
        let error = feed_members(&mut pump, 3, Destination::Buffer).unwrap_err();
        assert!(error.is_limit_exceeded(), "got {error}");
    }

    #[test]
    fn the_buffered_stream_cap_admits_exactly_the_bound() {
        let mut pump = stream_cap(Pump::new(MEMORY.clone(), chunk(64)), 2);
        feed_members(&mut pump, 2, Destination::Buffer).unwrap();
    }

    #[test]
    fn the_buffered_stream_cap_does_not_bound_a_streaming_destination() {
        // The same pump and a higher member count than the rejecting case above: only the
        // destination differs, which is what makes this the proof that the cap is not a property
        // of the engine.
        let mut pump = stream_cap(Pump::new(MEMORY.clone(), chunk(64)), 2);
        feed_members(&mut pump, 5, Destination::Stream).unwrap();
    }

    #[test]
    fn the_tighter_of_the_engine_stream_bound_and_the_buffering_cap_decides() {
        /// Declares its own stream bound, the way configured decompressor limits do.
        #[derive(Debug)]
        struct BoundedMembers(u64);

        // SAFETY: delegates to `Members`, which never writes and reports producing nothing.

        unsafe impl Codec for BoundedMembers {
            fn step(&mut self, input: &[u8], output: &mut [MaybeUninit<u8>], operation: Operation) -> Result<(Step, usize, usize)> {
                Members.step(input, output, operation)
            }

            fn stream_ended(&mut self) -> Result<StreamEnd> {
                Members.stream_ended()
            }

            fn max_streams(&self) -> Option<u64> {
                Some(self.0)
            }
        }

        // Whichever side is tighter must be the one that stops it at two members.
        for (engine, buffered) in [(2_u64, 4_u64), (4, 2)] {
            let mut pump = stream_cap(Pump::new(MEMORY.clone(), chunk(64)), buffered);
            let mut codec = BoundedMembers(engine);

            pump.push(view(b"member")).unwrap();
            pump.pull(&mut codec, Destination::Buffer).unwrap();
            pump.push(view(b"member")).unwrap();
            pump.pull(&mut codec, Destination::Buffer).unwrap();

            let error = pump.push(view(b"member")).unwrap_err();
            assert!(error.is_limit_exceeded(), "got {error} for engine {engine} and buffered {buffered}");
        }
    }

    #[test]
    fn the_tighter_of_the_engine_bound_and_the_buffering_ceiling_decides() {
        /// A passthrough that bounds its own output, the way configured decompressor limits do.
        #[derive(Debug)]
        struct Bounded {
            inner: Passthrough,
            maximum: u64,
        }

        // SAFETY: `step` delegates to `Passthrough`, whose reported counts are already sound.

        unsafe impl Codec for Bounded {
            fn step(&mut self, input: &[u8], output: &mut [MaybeUninit<u8>], operation: Operation) -> Result<(Step, usize, usize)> {
                self.inner.step(input, output, operation)
            }

            fn check_limits(&self, _total_in: u64, total_out: u64, _streams: u64) -> Result<()> {
                if total_out > self.maximum {
                    return Err(Error::output_limit_exceeded(total_out, self.maximum));
                }

                Ok(())
            }

            fn remaining_output(&self, total_out: u64) -> Option<u64> {
                Some(self.maximum.saturating_sub(total_out))
            }
        }

        // Whichever side is tighter, the pump must stop at four bytes plus the probe byte. Reading
        // a looser bound lets the engine produce past the tighter one before detection.
        for (maximum, buffered) in [(4, 8), (8, 4)] {
            let mut pump = ceiling(Pump::new(MEMORY.clone(), chunk(64)), buffered);
            pump.push(view(b"far too much")).unwrap();
            pump.end_input();

            let mut codec = Bounded {
                inner: Passthrough::default(),
                maximum,
            };
            let error = drain(&mut pump, &mut codec, Destination::Buffer).unwrap_err();

            assert!(
                error.is_limit_exceeded(),
                "got {error} for maximum {maximum} and ceiling {buffered}"
            );
            assert_eq!(
                pump.total_out(),
                5,
                "maximum {maximum} and ceiling {buffered} must stop at the tighter bound"
            );
        }
    }

    #[test]
    fn repeated_small_flushes_reuse_output_spare_capacity() {
        use std::alloc::{AllocError, Allocator, Global, Layout};
        use std::ptr::NonNull;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        use bytesbuf::alloc::BufferAllocator;

        #[derive(Clone)]
        struct CountingAlloc(Arc<AtomicUsize>);

        // SAFETY: Delegates directly to `Global` while counting allocations.
        unsafe impl Allocator for CountingAlloc {
            fn allocate(&self, layout: Layout) -> std::result::Result<NonNull<[u8]>, AllocError> {
                self.0.fetch_add(1, Ordering::Relaxed);
                Global.allocate(layout)
            }

            unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
                // SAFETY: Forwarding caller contract to `Global`.
                unsafe { Global.deallocate(ptr, layout) };
            }
        }

        let allocs = Arc::new(AtomicUsize::new(0));
        let mut pump = Pump::new(BufferAllocator::new(CountingAlloc(Arc::clone(&allocs))), chunk(256));
        let mut codec = Passthrough::default();
        let mut out = Vec::new();

        for _ in 0..32 {
            pump.push(BytesView::from_static(b"hi")).unwrap();
            pump.flush().unwrap();
            loop {
                match pump.pull(&mut codec, Destination::Stream).unwrap() {
                    Output::Data(data) => out.extend_from_slice(&data.to_vec()),
                    Output::Progress => {}
                    Output::NeedInput => break,
                    Output::Done => unreachable!(),
                }
            }
        }

        assert_eq!(out, b"hi".repeat(32));
        // 32 small flushes produce 64 bytes total and must reuse the initial block's spare tail
        // rather than allocating a fresh block on every flush.
        assert!(
            allocs.load(Ordering::Relaxed) <= 2,
            "expected spare tail reuse across small flushes, saw {} allocations",
            allocs.load(Ordering::Relaxed)
        );

        // Also cover discarding an unusable tiny spare tail (< MIN_FLUSH_OUTPUT) during Flush.
        let mut tiny_tail_pump = Pump::new(MEMORY.clone(), chunk(1024));
        let mut tiny_codec = Passthrough::default();
        // Fill almost all of the first 1008-byte inline block so remaining spare < MIN_FLUSH_OUTPUT (8).
        tiny_tail_pump.output.reserve(1008);
        let fill_len = tiny_tail_pump.output.first_unfilled_slice().len() - 4;
        tiny_tail_pump.output.put_byte_repeated(0xAA, fill_len);
        tiny_tail_pump.push(BytesView::from_static(b"tail")).unwrap();
        tiny_tail_pump.flush().unwrap();
        let mut flushed = Vec::new();
        loop {
            match tiny_tail_pump.pull(&mut tiny_codec, Destination::Stream).unwrap() {
                Output::Data(data) => flushed.extend_from_slice(&data.to_vec()),
                Output::Progress => {}
                Output::NeedInput => break,
                Output::Done => unreachable!(),
            }
        }
        assert!(flushed.ends_with(b"tail"));
    }
}
