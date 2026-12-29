// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Binds the deflate family to the engine, driven segment by segment.

use std::mem::MaybeUninit;

use flate2::{Compress, Decompress, FlushCompress, FlushDecompress, Status};

use crate::engine::{Codec, Operation, Step, StreamEnd};
use crate::error::{Error, Result};
use crate::flate::Wrapper;
use crate::level::Level;
use crate::limits::FormatLimits;
use crate::pool::{EngineKey, Pool};
use crate::trailing::TrailingData;

/// Narrows one engine-counter delta to the `usize` the pump works in.
///
/// Both slices handed to the engine are bounded by `usize`, so a delta that does not fit means the
/// engine's counters disagree with the supplied buffers. Saturation is incorrect because
/// `produced` is the count [`Pump::pull`][crate::engine::Pump::pull] declares initialized, so
/// over-reporting it is a soundness question rather than a cosmetic one, and `consumed` decides
/// whether the pump believes it made progress.
///
/// On a 64-bit target the conversion is a no-op and this cannot fail, which is why it is excluded
/// from coverage. It is required on narrower targets.
// A mutant that fixes the result to a small constant makes every engine step report a byte-sized
// delta. The pump then needs one step per byte and can time out before any assertion can fail.
#[cfg_attr(coverage_nightly, coverage(off))]
fn step_count(delta: u64) -> Result<usize> {
    usize::try_from(delta).map_err(|error| {
        Error::invalid_state(format!(
            "the flate engine reported a {delta}-byte step, which does not fit in a pointer-sized count"
        ))
        .with_source(error)
    })
}

// Native zlib-rs stream errors require invalid slices or an invalid stream order.
#[cfg_attr(coverage_nightly, coverage(off))]
#[cold]
// #[gamma::skip(literal.str_to_empty, literal.str_to_xyzzy, reason = "The native engine cannot report compression failure with valid slices and stream ordering.")]
fn compression_failed(error: flate2::CompressError) -> Error {
    Error::invalid_state("the compression engine reported a failure").with_source(error)
}

/// Drives `flate2`'s encoder for one compressed stream.
///
/// Owns the engine for the whole operation and hands it back to the pool on drop, so `compress` is
/// `Some` until then. `key` records the container and level the engine was built with, because
/// `reset` preserves both and a recycled engine is therefore only interchangeable with one built
/// the same way. Nothing here spans more than one stream: the deflate family does not concatenate.
#[derive(Debug)]
pub(crate) struct FlateCompress {
    /// `Some` until the engine is handed back in `drop`.
    compress: Option<Compress>,
    recycle: Pool,
    key: EngineKey,
}

impl FlateCompress {
    pub(crate) fn new(wrapper: Wrapper, level: Level, pool: Pool) -> Self {
        let key = EngineKey {
            wrapper,
            level: level.get(),
        };
        let compress = pool.take_compressor(key).unwrap_or_else(|| wrapper.compressor(level));

        Self {
            compress: Some(compress),
            recycle: pool,
            key,
        }
    }

    fn engine(&mut self) -> &mut Compress {
        self.compress.as_mut().expect("the engine is only taken in drop")
    }
}

impl Drop for FlateCompress {
    fn drop(&mut self) {
        self.recycle.return_compressor(self.key, &mut self.compress);
    }
}

// SAFETY: `step` writes through `flate2`'s `*_uninit` entry points, which take the uninitialized
// slice and report what they filled, so the count is the engine's own.
unsafe impl Codec for FlateCompress {
    // #[gamma::skip(try.propagate_to_unwrap, reason = "Valid slices and stream ordering prevent native compression errors; each counter delta fits its supplied slice.")]
    fn step(&mut self, input: &[u8], output: &mut [MaybeUninit<u8>], operation: Operation) -> Result<(Step, usize, usize)> {
        let flush = match operation {
            Operation::Process => FlushCompress::None,
            Operation::Flush => FlushCompress::Sync,
            Operation::Finish => FlushCompress::Finish,
        };

        let compress = self.engine();
        let before_in = compress.total_in();
        let before_out = compress.total_out();

        let status = compress.compress_uninit(input, output, flush).map_err(compression_failed)?;

        // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "The per-call consumed byte count is bounded by the input slice length, which already fits usize")]
        let consumed = step_count(compress.total_in() - before_in)?;
        // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "The per-call produced byte count is bounded by the output slice length, which already fits usize")]
        let produced = step_count(compress.total_out() - before_out)?;

        let step = match operation {
            _ if status == Status::StreamEnd => Step::StreamEnd,
            Operation::Flush if flush_complete(consumed, input.len(), produced, output.len()) => Step::FlushComplete,
            _ => Step::Continue,
        };

        Ok((step, consumed, produced))
    }

    fn stream_ended(&mut self) -> Result<StreamEnd> {
        Ok(StreamEnd::Complete)
    }
}

fn flush_complete(consumed: usize, input_len: usize, produced: usize, output_len: usize) -> bool {
    consumed == input_len && produced < output_len
}

/// Drives `flate2`'s decoder, across as many concatenated streams as the configuration allows.
///
/// Splits into three lifetimes. `decompress` and `recycle` last the whole operation, the engine
/// going back to the pool on drop. `limits`, `multi_stream` and `trailing_data` are the fixed
/// policy the builder chose. `needs_reset` spans one stream: it is set when a stream ends and
/// consumed before the next one starts, so the reset happens lazily and only if another stream
/// actually arrives.
///
/// `recycle` is absent for gzip because its decompressor cannot be pooled. The `flate2` reset takes
/// a boolean that cannot express gzip framing. A recycled engine decodes as raw deflate.
#[derive(Debug)]
pub(crate) struct FlateDecompress {
    /// `Some` until the engine is handed back in `drop`.
    decompress: Option<Decompress>,
    wrapper: Wrapper,
    limits: FormatLimits,
    multi_stream: bool,
    trailing_data: TrailingData,
    needs_reset: bool,
    /// Only present where some container's decompressor can actually be recycled.
    #[cfg(any(test, feature = "deflate", feature = "zlib"))]
    recycle: Pool,
}

impl FlateDecompress {
    pub(crate) fn new(wrapper: Wrapper, limits: FormatLimits, multi_stream: bool, trailing_data: TrailingData, pool: Pool) -> Self {
        // Only containers whose reset restores their framing can be recycled.
        let pool = if wrapper.reset_restores_framing() {
            pool
        } else {
            Pool::disabled().clone()
        };
        let decompress = Self::checkout(wrapper, &pool);

        #[cfg(not(any(test, feature = "deflate", feature = "zlib")))]
        drop(pool);

        Self {
            decompress: Some(decompress),
            wrapper,
            limits,
            multi_stream,
            trailing_data,
            needs_reset: false,
            #[cfg(any(test, feature = "deflate", feature = "zlib"))]
            recycle: pool,
        }
    }

    fn checkout(wrapper: Wrapper, pool: &Pool) -> Decompress {
        #[cfg(any(test, feature = "deflate", feature = "zlib"))]
        if let Some(engine) = pool.take_decompressor(wrapper) {
            return engine;
        }

        let _ = pool;
        wrapper.decompressor()
    }

    fn engine(&mut self) -> &mut Decompress {
        self.decompress.as_mut().expect("the engine is only taken in drop")
    }
}

#[cfg(any(test, feature = "deflate", feature = "zlib"))]
impl Drop for FlateDecompress {
    fn drop(&mut self) {
        self.recycle.return_decompressor(self.wrapper, &mut self.decompress);
    }
}

// SAFETY: `step` writes through `flate2`'s `*_uninit` entry points, which take the uninitialized
// slice and report what they filled, so the count is the engine's own.
unsafe impl Codec for FlateDecompress {
    fn step(&mut self, input: &[u8], output: &mut [MaybeUninit<u8>], _operation: Operation) -> Result<(Step, usize, usize)> {
        if self.needs_reset {
            match self.wrapper {
                #[cfg(any(test, feature = "deflate"))]
                Wrapper::Raw => self.engine().reset(false),
                #[cfg(any(test, feature = "zlib"))]
                Wrapper::Zlib => self.engine().reset(true),
                #[cfg(any(test, feature = "gzip"))]
                Wrapper::Gzip => {
                    // `Decompress::reset` cannot express gzip framing.
                    self.decompress = Some(self.wrapper.decompressor());
                }
            }
            self.needs_reset = false;
        }

        let wrapper = self.wrapper;
        let decompress = self.engine();
        let before_in = decompress.total_in();
        let before_out = decompress.total_out();

        let status = decompress
            .decompress_uninit(input, output, FlushDecompress::None)
            .map_err(|error| {
                Error::corrupt_data(format!("the compressed data is not a valid {} stream", wrapper.name())).with_source(error)
            })?;

        // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "The per-call consumed byte count is bounded by the input slice length, which already fits usize")]
        let consumed = step_count(decompress.total_in() - before_in)?;
        // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "The per-call produced byte count is bounded by the output slice length, which already fits usize")]
        let produced = step_count(decompress.total_out() - before_out)?;

        let step = if status == Status::StreamEnd {
            Step::StreamEnd
        } else {
            Step::Continue
        };

        Ok((step, consumed, produced))
    }

    fn stream_ended(&mut self) -> Result<StreamEnd> {
        if !self.multi_stream {
            return Ok(match self.trailing_data {
                TrailingData::Ignore => StreamEnd::Complete,
                TrailingData::Reject => StreamEnd::AwaitEof,
            });
        }

        self.needs_reset = true;
        Ok(StreamEnd::NextStream)
    }

    fn check_limits(&self, total_in: u64, total_out: u64, streams: u64) -> Result<()> {
        self.limits.check(total_in, total_out, streams)
    }

    // A small constant shrinks the slice offered per step without changing the result.
    // That can exceed the mutation harness's time budget.
    fn remaining_output(&self, total_out: u64) -> Option<u64> {
        self.limits.remaining_output(total_out)
    }

    fn max_streams(&self) -> Option<u64> {
        self.limits.max_streams()
    }
}

#[cfg_attr(coverage_nightly, coverage(off))]
#[cfg(test)]
mod tests {
    #[test]
    fn flush_completes_with_exactly_one_unused_output_byte() {
        let input = b"flush the complete prefix";
        let mut reference = FlateCompress::new(Wrapper::Zlib, Level::DEFAULT, Pool::disabled().clone());
        let mut roomy = [MaybeUninit::uninit(); 512];
        let (step, consumed, produced) = reference.step(input, &mut roomy, Operation::Flush).unwrap();
        assert_eq!(step, Step::FlushComplete);
        assert_eq!(consumed, input.len());

        let mut codec = FlateCompress::new(Wrapper::Zlib, Level::DEFAULT, Pool::disabled().clone());
        let mut output = vec![MaybeUninit::uninit(); produced + 1];
        assert_eq!(
            codec.step(input, &mut output, Operation::Flush).unwrap(),
            (Step::FlushComplete, input.len(), produced)
        );
    }

    #[test]
    fn flush_completion_requires_all_input_and_unused_output_capacity() {
        for (consumed, input_len, produced, output_len, expected) in [
            (0, 0, 0, 1, true),
            (1, 1, 1, 2, true),
            (0, 1, 0, 1, false),
            (1, 2, 1, 2, false),
            (1, 1, 1, 1, false),
            (0, 0, 0, 0, false),
        ] {
            assert_eq!(super::flush_complete(consumed, input_len, produced, output_len), expected);
        }
    }

    #[test]
    fn finished_encoder_failure_preserves_message_and_source() {
        let mut codec = FlateCompress::new(Wrapper::Zlib, Level::DEFAULT, Pool::disabled().clone());
        let mut output = [MaybeUninit::uninit(); 128];
        assert_eq!(codec.step(b"first", &mut output, Operation::Finish).unwrap().0, Step::StreamEnd);
        let error = codec.step(b"second", &mut output, Operation::Process).unwrap_err();
        assert!(error.is_invalid_state());
        assert!(!error.to_string().is_empty());

        // Intentional implementation-detail check: verify the engine's compression cause is not silently dropped.
        let mut current = std::error::Error::source(&error);
        let mut found = false;
        while let Some(source) = current {
            if source.is::<flate2::CompressError>() {
                found = true;
                break;
            }
            current = source.source();
        }
        assert!(found, "the finished-encoder failure must retain the compression engine error");
    }

    #[test]
    fn flate_reset_and_limit_forwarding() {
        use crate::engine::Codec as _;
        let limits = crate::limits::FormatLimits::new(Some(1), None, Some(2));
        let mut decoder = super::FlateDecompress::new(
            crate::flate::Wrapper::Zlib,
            limits,
            true,
            crate::TrailingData::Reject,
            crate::pool::Pool::disabled().clone(),
        );
        assert!(!decoder.needs_reset);
        decoder.check_limits(40_000, 40_000, 2).unwrap();
        assert!(decoder.check_limits(40_000, 40_001, 2).unwrap_err().is_limit_exceeded());
        assert!(decoder.check_limits(40_000, 40_000, 3).unwrap_err().is_limit_exceeded());
        decoder.needs_reset = true;
        let mut output = [std::mem::MaybeUninit::uninit(); 16];
        decoder.step(&[], &mut output, crate::engine::Operation::Process).unwrap();
        assert!(!decoder.needs_reset);
    }

    use super::*;

    #[test]
    fn wrappers_produce_distinguishable_headers() {
        // Guards the framing: a zlib stream must not be mistaken for a gzip one, and raw deflate
        // must carry no header at all.
        let mut headers = Vec::new();

        for wrapper in [Wrapper::Raw, Wrapper::Zlib, Wrapper::Gzip] {
            let mut codec = FlateCompress::new(wrapper, Level::DEFAULT, Pool::disabled().clone());
            let mut out = [MaybeUninit::uninit(); 64];
            let (_, _, produced) = codec.step(b"header check", &mut out, Operation::Finish).unwrap();

            // SAFETY: the engine reported initializing `produced` bytes.
            let bytes = unsafe { std::slice::from_raw_parts(out.as_ptr().cast::<u8>(), produced) };
            headers.push(bytes[..2].to_vec());
        }

        assert_eq!(headers[2], vec![0x1f, 0x8b], "gzip must carry its magic bytes");
        assert_ne!(headers[0], headers[1], "raw deflate and zlib must differ");
        assert_ne!(headers[1], headers[2], "zlib and gzip must differ");
    }

    #[test]
    fn dropping_a_pooled_compressor_returns_its_engine() {
        let pool = Pool::new();
        let key = EngineKey {
            wrapper: Wrapper::Gzip,
            level: Level::DEFAULT.get(),
        };

        drop(FlateCompress::new(Wrapper::Gzip, Level::DEFAULT, pool.clone()));

        assert!(pool.take_compressor(key).is_some(), "the engine must return to the pool");
    }

    #[test]
    fn dropping_a_pooled_decompressor_returns_its_engine() {
        let pool = Pool::new();

        drop(FlateDecompress::new(
            Wrapper::Zlib,
            FormatLimits::new(None, None, None),
            false,
            TrailingData::Reject,
            pool.clone(),
        ));

        assert!(
            pool.take_decompressor(Wrapper::Zlib).is_some(),
            "the engine must return to the pool"
        );
    }

    #[test]
    fn a_flush_reports_continue_until_a_small_output_buffer_catches_up() {
        let mut codec = FlateCompress::new(Wrapper::Gzip, Level::DEFAULT, Pool::disabled().clone());
        let mut scratch = [MaybeUninit::uninit(); 4096];

        let payload = b"flush boundary check payload";
        let (_, consumed, _) = codec.step(payload, &mut scratch, Operation::Process).unwrap();
        assert_eq!(consumed, payload.len(), "the engine must consume the complete input");

        // A one byte buffer cannot hold the whole flush in a single call, so the guard must
        // report `Continue`, not `FlushComplete`, while output remains buffered.
        let mut tiny = [MaybeUninit::uninit(); 1];
        let (step, consumed, produced) = codec.step(&[], &mut tiny, Operation::Flush).unwrap();
        assert_eq!(consumed, 0, "no new input was supplied");
        assert_eq!(produced, 1, "the engine must fill the one-byte buffer");
        assert_eq!(step, Step::Continue, "the flush cannot be complete while output remains buffered");

        // A generous buffer drains the rest of the same flush and reports completion. This must
        // be a single call, not a retry loop: calling `Flush` again after it already completed
        // asks flate2 to insert another sync marker, so the test issues exactly the
        // calls this one flush needs.
        let mut generous = [MaybeUninit::uninit(); 256];
        let (step, consumed, _) = codec.step(&[], &mut generous, Operation::Flush).unwrap();
        assert_eq!(consumed, 0, "no new input was supplied");
        assert_eq!(step, Step::FlushComplete, "a generous buffer must drain the remainder of the flush");
    }

    #[test]
    fn remaining_output_delegates_to_the_configured_limits() {
        let codec = FlateDecompress::new(
            Wrapper::Zlib,
            FormatLimits::new(None, Some(100), None),
            false,
            TrailingData::Reject,
            Pool::disabled().clone(),
        );

        assert_eq!(Codec::remaining_output(&codec, 40), Some(60));
        assert_eq!(Codec::remaining_output(&codec, 100), Some(0));
    }
}
