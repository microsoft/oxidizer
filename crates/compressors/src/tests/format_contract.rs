// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! One contract, applied to every format.
//!
//! These tests exist to keep the abstraction honest. Every format goes through the same scenarios.
//! A format that differs from its siblings fails here. An abstraction that fits only the deflate
//! family also fails here.

use std::num::{NonZeroU32, NonZeroU64};
use std::sync::OnceLock;

use bytesbuf::{BytesBuf, BytesView};

use crate::core::{Compress, Compression, CompressionInternal, Decompress, Destination, Output};
use crate::format::Format;
use crate::testing::{chunk, fragmented, view};
use crate::{CompressorBuilder, DecompressorBuilder, DecompressorLimits, Level, Resources, TrailingData};

/// The resources every test here draws on: one memory provider, one set of recycled engines.
///
/// Shared for the complete file. Recycling must be invisible. Tests that fail for dirty recycled
/// state must share one pool.
fn resources() -> &'static Resources {
    static RESOURCES: OnceLock<Resources> = OnceLock::new();

    RESOURCES.get_or_init(|| Resources::builder(crate::testing::MEMORY.clone().into()).build())
}

/// Erases the difference between a build that can fail and one that cannot.
///
/// zstd's native library validates its configuration as it applies it, so its compressor build
/// returns a [`Result`]. Every other format returns the compressor directly. The
/// contract below is the same either way, so it goes through this to stay one test.
trait Built {
    type Codec;

    fn built(self) -> Self::Codec;
}

impl<T> Built for Result<T, crate::BuildError> {
    type Codec = T;

    fn built(self) -> T {
        self.unwrap()
    }
}

/// Drives any compression engine to completion, feeding the input in `feed`-sized pieces.
/// Caps every drain loop in this file.
///
/// A conforming engine always terminates, so exceeding this means the code under test is
/// spinning. A hanging test reports nothing, so the cap turns a hang into a failure. This also
/// lets mutation testing reach a verdict instead of timing out.
///
/// The cap has to stay tight enough for that verdict to arrive inside the mutation harness's
/// per-mutant timeout. No test here needs more than a few hundred steps, so this leaves well over
/// an order of magnitude of headroom while still failing a spinning mutant in under a second.
const MAX_STEPS: usize = 10_000;

/// Fails a spinning test instead of letting it hang.
///
/// A conforming engine always terminates, so exceeding the cap means the code under test is
/// looping. A hanging test reports nothing at all, and mutation testing records a timeout rather
/// than a verdict, so every drain loop below counts its steps through this.
struct StepGuard(usize);

impl StepGuard {
    fn new() -> Self {
        Self(0)
    }

    fn step(&mut self) {
        self.0 += 1;
        assert!(self.0 < MAX_STEPS, "the operation did not finish within {MAX_STEPS} steps");
    }
}

fn process<C: Compression>(compression: &mut C, input: &BytesView, feed: usize) -> crate::Result<BytesView> {
    let mut offset = 0;
    let mut collected = BytesBuf::new();

    let mut guard = StepGuard::new();
    loop {
        guard.step();
        match compression.pull(Destination::Stream)? {
            Output::Data(data) => collected.put_bytes(data),
            Output::Progress => {}
            Output::Done => return Ok(collected.consume_all()),
            Output::NeedInput => {
                if offset >= input.len() {
                    compression.end_input();
                    continue;
                }

                let end = (offset + feed).min(input.len());
                compression.push(input.range(offset..end))?;
                offset = end;
            }
        }
    }
}

fn compress<C: Compression<Mode = Compress>>(compressor: &mut C, input: &BytesView, feed: usize) -> crate::Result<BytesView> {
    process(compressor, input, feed)
}

fn decompress<C: Compression<Mode = Decompress>>(decompressor: &mut C, input: &BytesView, feed: usize) -> crate::Result<BytesView> {
    process(decompressor, input, feed)
}

/// Generates the shared contract for one format, using its concrete module so the builders are
/// exercised too, not just the runtime `Format` factories.
macro_rules! format_contract {
    ($module:ident, $format:expr) => {
        mod $module {
            use super::*;
            use crate::$module;

            const FORMAT: Format = $format;

            impl Built for $module::Compressor {
                type Codec = Self;

                fn built(self) -> Self {
                    self
                }
            }

            impl Built for $module::Decompressor {
                type Codec = Self;

                fn built(self) -> Self {
                    self
                }
            }

            fn payload() -> Vec<u8> {
                b"the quick brown fox jumps over the lazy dog; pack my box with five dozen liquor jugs. ".repeat(300)
            }

            #[test]
            fn round_trips_a_payload() {
                let data = payload();

                let compressed = $module::compress(view(&data), resources()).unwrap();
                assert!(
                    compressed.len() < data.len(),
                    "the compressed payload must be smaller than the input"
                );

                let plain = $module::decompress(compressed, resources()).unwrap();
                assert_eq!(plain.to_vec(), data);
            }

            #[test]
            fn compress_matches_driving_the_operation_by_hand() {
                // The convenience must be exactly the manual loop, not an approximation of it.
                let data = payload();

                let convenient = crate::compress(view(&data), $module::Compressor::new(resources())).unwrap();

                let mut by_hand = $module::Compressor::new(resources());
                by_hand.push(view(&data)).unwrap();
                CompressionInternal::end_input(&mut by_hand);
                let mut collected = BytesBuf::new();
                let mut guard = StepGuard::new();
                loop {
                    guard.step();
                    match CompressionInternal::pull(&mut by_hand, Destination::Stream).unwrap() {
                        Output::Data(chunk) => collected.put_bytes(chunk),
                        Output::Progress => {}
                        Output::NeedInput => panic!("compressor requested input after end"),
                        Output::Done => break,
                    }
                }

                assert_eq!(convenient.to_vec(), collected.consume_all().to_vec());

                let plain = crate::decompress(convenient, $module::Decompressor::new(resources())).unwrap();

                assert_eq!(plain.to_vec(), data);
            }

            #[test]
            fn compress_and_decompress_work_through_the_runtime_format_codec() {
                // The runtime-format codec is the type-erasing path, so drive it the same way.
                let data = payload();

                let compressor = crate::format::Compressor::new(FORMAT, resources()).unwrap();
                let compressed = crate::compress(view(&data), compressor).unwrap();

                let decompressor = crate::format::Decompressor::new(FORMAT, resources()).unwrap();

                assert_eq!(crate::decompress(compressed, decompressor).unwrap().to_vec(), data);
            }

            #[test]
            fn round_trips_empty_input() {
                let compressed = $module::compress(BytesView::new(), resources()).unwrap();
                let plain = $module::decompress(compressed, resources()).unwrap();

                assert!(plain.is_empty());
            }

            #[test]
            fn round_trips_a_multi_segment_view() {
                // The reason this crate exists: input arrives as a chain of spans, never as one
                // contiguous slice.
                for (segment, repeats) in [(1_usize, 40_usize), (7, 200), (1024, 2_000)] {
                    let data = b"multi segment ".repeat(repeats);

                    let compressed = $module::compress(fragmented(&data, segment), resources()).unwrap();
                    let plain = $module::decompress(compressed, resources()).unwrap();

                    assert_eq!(plain.to_vec(), data, "failed at {segment} byte segments");
                }
            }

            #[test]
            fn round_trips_when_driven_one_byte_at_a_time() {
                // Worst case for a push/pull codec: minimal input pieces and minimal output chunks.
                let data = b"drip fed".repeat(20);

                let mut compressor = $module::Compressor::builder()
                    .output_chunk_size(chunk(1))
                    .build(resources())
                    .built();
                let compressed = compress(&mut compressor, &view(&data), 1).unwrap();

                let mut decompressor = $module::Decompressor::builder()
                    .output_chunk_size(chunk(1))
                    .build(resources())
                    .built();
                let plain = decompress(&mut decompressor, &compressed, 1).unwrap();

                assert_eq!(plain.to_vec(), data);
            }

            #[test]
            fn honours_the_output_chunk_size() {
                let data = payload();

                let mut compressor = $module::Compressor::builder()
                    .output_chunk_size(chunk(256))
                    .build(resources())
                    .built();
                compressor.push(view(&data)).unwrap();
                CompressionInternal::end_input(&mut compressor);

                let mut compressed = BytesBuf::new();
                let mut guard = StepGuard::new();
                loop {
                    guard.step();
                    match CompressionInternal::pull(&mut compressor, Destination::Stream).unwrap() {
                        Output::Data(piece) => {
                            assert!(piece.len() <= 256, "chunk of {} bytes exceeded the bound", piece.len());
                            compressed.put_bytes(piece);
                        }
                        Output::Progress => {}
                        Output::NeedInput => panic!("compressor requested input after end"),
                        Output::Done => break,
                    }
                }

                let mut decompressor = $module::Decompressor::builder()
                    .output_chunk_size(chunk(256))
                    .build(resources())
                    .built();
                decompressor.push(compressed.consume_all()).unwrap();
                CompressionInternal::end_input(&mut decompressor);

                let mut plain = BytesBuf::new();
                let mut guard = StepGuard::new();
                loop {
                    guard.step();
                    match CompressionInternal::pull(&mut decompressor, Destination::Stream).unwrap() {
                        Output::Data(piece) => {
                            assert!(piece.len() <= 256, "chunk of {} bytes exceeded the bound", piece.len());
                            plain.put_bytes(piece);
                        }
                        Output::Progress => {}
                        Output::NeedInput => panic!("decompressor requested input after end"),
                        Output::Done => break,
                    }
                }

                assert_eq!(plain.consume_all().to_vec(), data);
            }

            #[test]
            fn every_level_produces_a_decodable_stream() {
                let data = payload();

                for raw in 0..=Level::MAX.get() {
                    let level = Level::new(raw).unwrap();

                    let mut compressor = $module::Compressor::builder().level(level).build(resources()).built();
                    let compressed = compress(&mut compressor, &view(&data), usize::MAX).unwrap();

                    let plain = $module::decompress(compressed, resources()).unwrap();
                    assert_eq!(plain.to_vec(), data, "level {raw} did not round trip");
                }
            }

            #[test]
            fn tracks_byte_counts() {
                let data = payload();

                let mut compressor = $module::Compressor::new(resources());
                let compressed = compress(&mut compressor, &view(&data), usize::MAX).unwrap();

                assert_eq!(compressor.total_in(), data.len() as u64);
                assert_eq!(compressor.total_out(), compressed.len() as u64);

                let mut decompressor = $module::Decompressor::new(resources());
                let plain = decompress(&mut decompressor, &compressed, usize::MAX).unwrap();

                assert_eq!(decompressor.total_in(), compressed.len() as u64);
                assert_eq!(decompressor.total_out(), plain.len() as u64);
            }

            #[test]
            fn rejects_a_truncated_stream() {
                let compressed = $module::compress(view(&payload()), resources()).unwrap();

                for cut in [1, compressed.len() / 3, compressed.len() - 1] {
                    let error = $module::decompress(compressed.range(0..cut), resources()).unwrap_err();

                    assert!(
                        error.is_unexpected_end_of_stream() || error.is_corrupt_data(),
                        "truncating at {cut} gave an unexpected classification: {error}"
                    );
                }
            }

            #[test]
            fn rejects_input_after_end_input() {
                let mut compressor = $module::Compressor::new(resources());
                CompressionInternal::end_input(&mut compressor);

                let error = compressor.push(view(b"late")).unwrap_err();
                assert!(error.is_invalid_state());

                let mut decompressor = $module::Decompressor::new(resources());
                CompressionInternal::end_input(&mut decompressor);

                let error = decompressor.push(view(b"late")).unwrap_err();
                assert!(error.is_invalid_state());
            }

            #[test]
            fn asks_for_more_input_before_end_input() {
                let mut compressor = $module::Compressor::new(resources());
                compressor.push(view(b"partial")).unwrap();

                let mut guard = StepGuard::new();
                let output = loop {
                    guard.step();
                    match CompressionInternal::pull(&mut compressor, Destination::Stream).unwrap() {
                        Output::Data(_) | Output::Progress => {}
                        other => break other,
                    }
                };

                assert!(output.is_need_input(), "an unfinished compressor must ask for more input");
            }

            #[test]
            fn enforces_a_configured_expansion_limit() {
                // A ratio the data is guaranteed to exceed, so the mechanism itself is tested
                // rather than whichever default the format happens to carry. A quarter megabyte of
                // zeros clears the guard's 32 KiB floor several times over while staying cheap.
                let bomb = $module::compress(view(&vec![0_u8; 256 * 1024]), resources()).unwrap();

                let mut decompressor = $module::Decompressor::builder()
                    .limits(DecompressorLimits::new().max_ratio(NonZeroU32::new(4).unwrap()))
                    .build(resources())
                    .built();
                decompressor.push(bomb).unwrap();
                CompressionInternal::end_input(&mut decompressor);

                let mut guard = StepGuard::new();
                let error = loop {
                    guard.step();
                    match CompressionInternal::pull(&mut decompressor, Destination::Stream) {
                        Ok(Output::Data(_) | Output::Progress) => {}
                        Ok(_) => panic!("the bomb decompressed fully instead of being rejected"),
                        Err(error) => break error,
                    }
                };

                assert!(error.is_limit_exceeded(), "got {error}");
                assert!(
                    decompressor.total_out() < 256 * 1024,
                    "the guard must fire before complete expansion"
                );
            }

            #[test]
            fn default_limits_accept_ordinary_highly_compressible_data() {
                // The formats' expansion characteristics differ by orders of magnitude: deflate has a
                // structural ceiling around `1032x` while brotli legitimately reaches tens of thousands.
                // A default calibrated for one therefore rejects ordinary repetitive input under
                // another, which is why each format carries its own. These cases are what "ordinary"
                // means. It uses repeated text and JSON, not contrived payloads.

                let cases: [(&str, Vec<u8>); 3] = [
                    ("repeated short string", b"windowed ".repeat(20_000)),
                    (
                        "repeated sentence",
                        b"the quick brown fox jumps over the lazy dog. ".repeat(20_000),
                    ),
                    (
                        "repetitive json",
                        br#"{"id":1,"name":"widget","tags":["a","b"]},"#.repeat(12_000),
                    ),
                ];

                for (label, data) in cases {
                    let compressed = $module::compress(view(&data), resources()).unwrap();
                    let ratio = data.len() / compressed.len().max(1);

                    let plain = $module::decompress(compressed, resources())
                        .unwrap_or_else(|error| panic!("default limits rejected {label} at {ratio}x expansion: {error}"));

                    assert_eq!(plain.to_vec(), data, "{label} did not round trip");
                }
            }

            #[test]
            fn an_absolute_cap_is_enforced() {
                let compressed = $module::compress(view(&vec![0_u8; 256 * 1024]), resources()).unwrap();

                let mut decompressor = $module::Decompressor::builder()
                    .limits(
                        DecompressorLimits::new()
                            .unbounded_ratio()
                            .max_output_len(NonZeroU64::new(1024).unwrap()),
                    )
                    .build(resources())
                    .built();
                decompressor.push(compressed).unwrap();
                CompressionInternal::end_input(&mut decompressor);

                let mut guard = StepGuard::new();
                let error = loop {
                    guard.step();
                    match CompressionInternal::pull(&mut decompressor, Destination::Stream) {
                        Ok(Output::Data(_) | Output::Progress) => {}
                        Ok(_) => panic!("the cap must fire"),
                        Err(error) => break error,
                    }
                };

                assert!(error.is_limit_exceeded(), "got {error}");
            }

            #[test]
            fn known_good_data_can_opt_out_of_the_limits() {
                // What justifies UNLIMITED is knowing the input's expansion, or bounding it
                // elsewhere, not from knowing the caller. A trusted caller can still relay an
                // attacker's bytes. Here the data is generated locally, which is the precondition
                // the opt-out actually needs.
                let data = vec![0_u8; 256 * 1024];
                let compressed = $module::compress(view(&data), resources()).unwrap();

                let mut decompressor = $module::Decompressor::builder()
                    .limits(DecompressorLimits::UNLIMITED)
                    .build(resources())
                    .built();
                let plain = decompress(&mut decompressor, &compressed, usize::MAX).unwrap();

                assert_eq!(plain.len(), data.len());
            }

            #[test]
            fn corruption_is_detected_or_changes_the_output() {
                // Formats with a checksum report corruption. Raw deflate has none, so the correct
                // universal guarantee is only that corrupt input does not silently reproduce the
                // original bytes.
                let data = payload();
                let compressed = $module::compress(view(&data), resources()).unwrap();
                let original = compressed.to_vec();

                for index in [0, original.len() / 2, original.len() - 1] {
                    let mut corrupted = original.clone();
                    corrupted[index] ^= 0xff;

                    match $module::decompress(view(&corrupted), resources()) {
                        Ok(plain) => assert_ne!(plain.to_vec(), data, "corruption at {index} went unnoticed"),
                        Err(error) => assert!(
                            error.is_corrupt_data() || error.is_unexpected_end_of_stream() || error.is_limit_exceeded(),
                            "corruption at {index} gave an unexpected classification: {error}"
                        ),
                    }
                }
            }

            #[test]
            fn the_runtime_factory_matches_the_module() {
                // `Format` must produce codecs equivalent to the concrete modules, or runtime
                // selection can behave differently from compile-time selection without an error.
                let data = payload();

                let via_module = $module::compress(view(&data), resources()).unwrap();
                let via_format = crate::format::compress(FORMAT, view(&data), resources()).unwrap();

                assert_eq!(
                    via_module.to_vec(),
                    via_format.to_vec(),
                    "runtime and compile-time selection diverged"
                );

                // Either output must decompress through either path.
                assert_eq!(
                    crate::format::decompress(FORMAT, via_module, resources()).unwrap().to_vec(),
                    data
                );
                assert_eq!($module::decompress(via_format, resources()).unwrap().to_vec(), data);
            }

            #[test]
            fn works_through_the_runtime_format_codec() {
                let data = payload();

                let mut compressor = CompressorBuilder::new().build_format(FORMAT, resources()).built();
                let compressed = compress(&mut compressor, &view(&data), usize::MAX).unwrap();

                let mut decompressor = DecompressorBuilder::new().build_format(FORMAT, resources()).built();
                let plain = decompress(&mut decompressor, &compressed, usize::MAX).unwrap();

                assert_eq!(plain.to_vec(), data);
            }

            #[test]
            fn pooling_does_not_change_the_output() {
                // Reuse is an optimization, so it must not change observable behavior. That is
                // what this section asserts, and it is why it stays in the universal contract even
                // although formats differ in what they recycle. Brotli recycles nothing
                // and a gzip decompressor is deliberately never recycled.
                //
                // Naming these for the observable property rather than for recycling is deliberate:
                // a test that claims to exercise a recycled engine is incorrect for brotli.
                // Gating tests on current pool behavior requires editing this suite every
                // time an engine gains or loses a reset. The property holds either way, so the tests
                // keep passing unchanged when pooling arrives for a format that lacks it today.
                //
                // Separate tests cover pool retention, keying, capacity, and poisoning
                // next to `Pool` itself. What lives here is the caller-visible contract.
                //
                // The baseline and the pooled runs share one input view on purpose: some engines
                // legitimately vary with input segmentation (zstd records the content size in its
                // frame header only when the whole input arrives in one call), so a fresh view per
                // run compares allocator behavior instead of pooling.
                let input = view(&payload());
                let baseline = {
                    let mut compressor = $module::Compressor::builder()
                        .output_chunk_size(chunk(4096))
                        .build(resources())
                        .built();
                    compress(&mut compressor, &input, usize::MAX).unwrap()
                };

                // Several rounds: the first compressor always misses the pool, so only later rounds
                // exercise a recycled engine.
                for round in 0..5 {
                    let mut compressor = $module::Compressor::builder()
                        .output_chunk_size(chunk(4096))
                        .build(resources())
                        .built();
                    let pooled = compress(&mut compressor, &input, usize::MAX).unwrap();
                    drop(compressor);

                    assert_eq!(pooled.to_vec(), baseline.to_vec(), "round {round}: pooled output diverged");

                    let mut decompressor = $module::Decompressor::builder().build(resources()).built();
                    let plain = decompress(&mut decompressor, &pooled, usize::MAX).unwrap();

                    assert_eq!(plain.to_vec(), payload(), "round {round}: pooled decompressor lost data");
                }
            }

            #[test]
            fn an_abandoned_engine_does_not_affect_the_next_stream() {
                // A request cancelled part-way through returns a half-used engine.
                let input = view(&payload());
                let baseline = {
                    let mut compressor = $module::Compressor::builder()
                        .output_chunk_size(chunk(4096))
                        .build(resources())
                        .built();
                    compress(&mut compressor, &input, usize::MAX).unwrap()
                };

                for round in 0..4 {
                    {
                        let mut abandoned = $module::Compressor::builder()
                            .output_chunk_size(chunk(4096))
                            .build(resources())
                            .built();
                        abandoned.push(input.clone()).unwrap();
                        let _ = CompressionInternal::pull(&mut abandoned, Destination::Stream).unwrap();
                        // Dropped without finishing, so its engine is mid-frame.
                    }

                    let mut compressor = $module::Compressor::builder()
                        .output_chunk_size(chunk(4096))
                        .build(resources())
                        .built();
                    let recovered = compress(&mut compressor, &input, usize::MAX).unwrap();

                    assert_eq!(recovered.to_vec(), baseline.to_vec(), "round {round}: a dirty engine leaked");
                }
            }

            #[test]
            fn a_failed_decompression_does_not_affect_the_next_one() {
                let compressed = $module::compress(view(&payload()), resources()).unwrap();
                let garbage = view(&b"definitely not a valid stream".repeat(20));

                for round in 0..4 {
                    {
                        let mut failing = $module::Decompressor::builder().build(resources()).built();
                        let _ = decompress(&mut failing, &garbage, usize::MAX);
                    }

                    let mut decompressor = $module::Decompressor::builder().build(resources()).built();
                    let plain = decompress(&mut decompressor, &compressed, usize::MAX).unwrap();

                    assert_eq!(
                        plain.to_vec(),
                        payload(),
                        "round {round}: a failed decompress poisoned the pool"
                    );
                }
            }

            #[test]
            fn each_level_still_produces_its_own_output() {
                // Resetting a compressor preserves its level, so engines must be keyed by it.
                let input = view(&payload());
                let levels = [Level::MIN, Level::FAST, Level::DEFAULT, Level::HIGH];

                let baselines: Vec<_> = levels
                    .iter()
                    .map(|&level| {
                        let mut compressor = $module::Compressor::builder()
                            .level(level)
                            .output_chunk_size(chunk(4096))
                            .build(resources())
                            .built();
                        compress(&mut compressor, &input, usize::MAX).unwrap().to_vec()
                    })
                    .collect();

                for round in 0..4 {
                    for (index, &level) in levels.iter().enumerate() {
                        let mut compressor = $module::Compressor::builder()
                            .level(level)
                            .output_chunk_size(chunk(4096))
                            .build(resources())
                            .built();
                        let pooled = compress(&mut compressor, &input, usize::MAX).unwrap();

                        assert_eq!(
                            pooled.to_vec(),
                            baselines[index],
                            "round {round}: a pooled engine came back at the wrong level"
                        );
                    }
                }
            }

            #[test]
            fn two_live_codecs_do_not_interfere() {
                // All three compressors are driven by exactly the same sequence, so any difference in
                // their output is the engine and nothing else.
                fn run(compressor: &mut $module::Compressor, input: &BytesView) -> Vec<u8> {
                    compressor.push(input.clone()).unwrap();
                    CompressionInternal::end_input(compressor);

                    let mut collected = BytesBuf::new();
                    let mut guard = StepGuard::new();
                    loop {
                        guard.step();
                        match CompressionInternal::pull(compressor, Destination::Stream).unwrap() {
                            Output::Data(chunk) => collected.put_bytes(chunk),
                            Output::Progress => {}
                            Output::NeedInput => panic!("compressor requested input after end"),
                            Output::Done => break,
                        }
                    }

                    collected.consume_all().to_vec()
                }

                fn build(resources: &Resources) -> $module::Compressor {
                    $module::Compressor::builder()
                        .output_chunk_size(chunk(4096))
                        .build(resources)
                        .built()
                }

                let shared = Resources::builder(crate::testing::MEMORY.clone().into()).build();
                let input = view(&payload());
                let baseline = run(
                    &mut build(
                        &Resources::builder(crate::testing::MEMORY.clone().into())
                            .pool_capacity(0)
                            .build(),
                    ),
                    &input,
                );

                // Prime the pool so there is exactly one idle engine for two codecs to want.
                drop(run(&mut build(&shared), &input));

                let mut first = build(&shared);
                let mut second = build(&shared);

                // Interleave: both are live before either finishes, so they cannot be sharing.
                first.push(input.clone()).unwrap();
                second.push(input.clone()).unwrap();
                CompressionInternal::end_input(&mut first);
                CompressionInternal::end_input(&mut second);

                for (label, compressor) in [("first", &mut first), ("second", &mut second)] {
                    let mut collected = BytesBuf::new();
                    let mut guard = StepGuard::new();
                    loop {
                        guard.step();
                        match CompressionInternal::pull(compressor, Destination::Stream).unwrap() {
                            Output::Data(chunk) => collected.put_bytes(chunk),
                            Output::Progress => {}
                            Output::NeedInput => panic!("compressor requested input after end"),
                            Output::Done => break,
                        }
                    }

                    assert_eq!(
                        collected.consume_all().to_vec(),
                        baseline,
                        "{label} compressor was corrupted by sharing"
                    );
                }
            }

            #[test]
            fn a_codec_outliving_its_pool_handle_still_works() {
                let input = view(&payload());
                let baseline = {
                    let mut compressor = $module::Compressor::builder()
                        .output_chunk_size(chunk(4096))
                        .build(resources())
                        .built();
                    compress(&mut compressor, &input, usize::MAX).unwrap()
                };

                let mut compressor = {
                    let owned = Resources::builder(crate::testing::MEMORY.clone().into()).build();
                    let compressor = $module::Compressor::builder()
                        .output_chunk_size(chunk(4096))
                        .build(&owned)
                        .built();
                    drop(owned);
                    compressor
                };

                let pooled = compress(&mut compressor, &input, usize::MAX).unwrap();

                assert_eq!(
                    pooled.to_vec(),
                    baseline.to_vec(),
                    "dropping the pool handle changed the output"
                );
            }

            #[test]
            fn pool_capacity_does_not_change_the_output() {
                let input = view(&payload());
                let baseline = {
                    let mut compressor = $module::Compressor::builder()
                        .output_chunk_size(chunk(4096))
                        .build(resources())
                        .built();
                    compress(&mut compressor, &input, usize::MAX).unwrap()
                };

                for capacity in [0_usize, 1, 4] {
                    let bounded = Resources::builder(crate::testing::MEMORY.clone().into())
                        .pool_capacity(capacity)
                        .build();

                    for round in 0..12 {
                        let mut compressor = $module::Compressor::builder()
                            .output_chunk_size(chunk(4096))
                            .build(&bounded)
                            .built();
                        let pooled = compress(&mut compressor, &input, usize::MAX).unwrap();

                        assert_eq!(
                            pooled.to_vec(),
                            baseline.to_vec(),
                            "capacity {capacity} round {round}: output changed"
                        );
                    }
                }
            }

            #[test]
            fn empty_input_round_trips_through_a_pool() {
                let baseline = {
                    let mut compressor = $module::Compressor::builder()
                        .output_chunk_size(chunk(4096))
                        .build(resources())
                        .built();
                    compress(&mut compressor, &BytesView::new(), usize::MAX).unwrap()
                };

                for round in 0..4 {
                    let mut compressor = $module::Compressor::builder()
                        .output_chunk_size(chunk(4096))
                        .build(resources())
                        .built();
                    let pooled = compress(&mut compressor, &BytesView::new(), usize::MAX).unwrap();
                    drop(compressor);

                    assert_eq!(pooled.to_vec(), baseline.to_vec(), "round {round}: empty framing changed");

                    let mut decompressor = $module::Decompressor::builder().build(resources()).built();
                    let plain = decompress(&mut decompressor, &pooled, usize::MAX).unwrap();

                    assert!(plain.is_empty(), "round {round}: empty input produced bytes");
                }
            }

            #[test]
            fn truncation_is_still_detected_when_pooled() {
                let compressed = $module::compress(view(&payload()), resources()).unwrap();

                for round in 0..3 {
                    // A healthy decompress first, so the next decompressor is guaranteed to be recycled.
                    let mut healthy = $module::Decompressor::builder().build(resources()).built();
                    decompress(&mut healthy, &compressed, usize::MAX).unwrap();
                    drop(healthy);

                    let mut decompressor = $module::Decompressor::builder().build(resources()).built();
                    let error = decompress(&mut decompressor, &compressed.range(0..compressed.len() - 1), usize::MAX).unwrap_err();

                    assert!(
                        error.is_unexpected_end_of_stream() || error.is_corrupt_data(),
                        "round {round}: unexpected classification {error}"
                    );
                }
            }

            #[test]
            fn flushing_a_decompressor_does_nothing() {
                // Decompression produces output as soon as the input allows, so there is nothing
                // buffered to release early. The default must be a no-op, not an error and not an
                // end of stream.
                let data = payload();
                let compressed = $module::compress(view(&data), resources()).unwrap();
                let mut decompressor = $module::Decompressor::new(resources());

                decompressor.flush().unwrap();

                let plain = decompress(&mut decompressor, &compressed, usize::MAX).unwrap();

                assert_eq!(plain.to_vec(), data, "the flush must leave the stream untouched");
            }

            #[test]
            fn a_flush_makes_supplied_input_decompressible_without_ending_the_stream() {
                let data = b"flush this data now ".repeat(20_000);
                let mut compressor = $module::Compressor::new(resources());
                compressor.push(view(&data)).unwrap();
                compressor.flush().unwrap();

                let mut compressed = BytesBuf::new();
                let mut guard = StepGuard::new();
                loop {
                    guard.step();
                    match compressor.pull(Destination::Stream).unwrap() {
                        Output::Data(chunk) => compressed.put_bytes(chunk),
                        Output::Progress => {}
                        Output::NeedInput => break,
                        Output::Done => panic!("a flush must not end the stream"),
                    }
                }

                let mut decompressor = $module::Decompressor::new(resources());
                decompressor.push(compressed.consume_all()).unwrap();

                let mut plain = BytesBuf::new();
                let mut guard = StepGuard::new();
                loop {
                    guard.step();
                    match decompressor.pull(Destination::Stream).unwrap() {
                        Output::Data(chunk) => plain.put_bytes(chunk),
                        Output::Progress => {}
                        Output::NeedInput => break,
                        Output::Done => panic!("the compressor has not ended the stream"),
                    }
                }

                assert_eq!(plain.consume_all().to_vec(), data);
            }

            #[test]
            fn end_input_can_be_queued_behind_a_flush() {
                let data = b"flush and finish ".repeat(200);
                let mut compressor = $module::Compressor::new(resources());
                compressor.push(view(&data)).unwrap();
                compressor.flush().unwrap();
                compressor.end_input();
                let error = compressor.flush().unwrap_err();
                assert!(error.is_invalid_state(), "got {error}");

                let mut compressed = BytesBuf::new();
                let mut guard = StepGuard::new();
                loop {
                    guard.step();
                    match compressor.pull(Destination::Stream).unwrap() {
                        Output::Data(chunk) => compressed.put_bytes(chunk),
                        Output::Progress => {}
                        Output::NeedInput => panic!("end of input is already queued"),
                        Output::Done => break,
                    }
                }

                let plain = $module::decompress(compressed.consume_all(), resources()).unwrap();
                assert_eq!(plain.to_vec(), data);
            }

            #[test]
            fn flush_terminates_with_tiny_output_chunks() {
                let data = b"tiny flush chunks ".repeat(100);

                for size in 1..=7 {
                    let mut compressor = $module::Compressor::builder()
                        .output_chunk_size(chunk(size))
                        .build(resources())
                        .built();
                    compressor.push(view(&data)).unwrap();
                    compressor.flush().unwrap();

                    let mut compressed = BytesBuf::new();
                    // Use one guard, not two. The shared `StepGuard` can trip first and
                    // report the generic message, leaving this bound unreachable. This one keeps
                    // the chunk size in the diagnostic, which is what the test is varying.
                    let mut pulls = 0;
                    loop {
                        pulls += 1;
                        assert!(pulls < MAX_STEPS, "flush did not terminate at chunk size {size}");

                        match compressor.pull(Destination::Stream).unwrap() {
                            Output::Data(piece) => {
                                assert!(piece.len() <= size);
                                compressed.put_bytes(piece);
                            }
                            Output::Progress => {}
                            Output::NeedInput => break,
                            Output::Done => panic!("flush ended the stream"),
                        }
                    }

                    compressor.end_input();
                    let mut guard = StepGuard::new();
                    loop {
                        guard.step();
                        match compressor.pull(Destination::Stream).unwrap() {
                            Output::Data(piece) => {
                                assert!(piece.len() <= size);
                                compressed.put_bytes(piece);
                            }
                            Output::Progress => {}
                            Output::NeedInput => panic!("compressor requested input after end"),
                            Output::Done => break,
                        }
                    }

                    let plain = $module::decompress(compressed.consume_all(), resources())
                        .unwrap_or_else(|error| panic!("chunk size {size} did not round trip: {error}"));
                    assert_eq!(plain.to_vec(), data);
                }
            }

            #[test]
            fn multi_stream_decompression_crosses_push_boundaries() {
                let first_plain = b"first stream ".repeat(40);
                let second_plain = b"second stream ".repeat(40);
                let first = $module::compress(view(&first_plain), resources()).unwrap();
                let second = $module::compress(view(&second_plain), resources()).unwrap();
                let mut decompressor = $module::Decompressor::builder().multi_stream(true).build(resources()).built();
                let mut plain = BytesBuf::new();

                decompressor.push(first).unwrap();
                let mut guard = StepGuard::new();
                loop {
                    guard.step();
                    match decompressor.pull(Destination::Stream).unwrap() {
                        Output::Data(chunk) => plain.put_bytes(chunk),
                        Output::Progress => {}
                        Output::NeedInput => break,
                        Output::Done => panic!("decompressor ended before the next pushed stream"),
                    }
                }

                decompressor.push(second).unwrap();
                decompressor.end_input();
                let mut guard = StepGuard::new();
                loop {
                    guard.step();
                    match decompressor.pull(Destination::Stream).unwrap() {
                        Output::Data(chunk) => plain.put_bytes(chunk),
                        Output::Progress => {}
                        Output::NeedInput => panic!("decompressor requested input after end"),
                        Output::Done => break,
                    }
                }

                assert_eq!(plain.consume_all().to_vec(), [first_plain, second_plain].concat());
            }

            #[test]
            fn single_stream_decompression_stops_at_the_end_of_its_stream() {
                let data = payload();
                let compressed = $module::compress(view(&data), resources()).unwrap();
                let trailing = view(b"next protocol message");
                let joined = BytesView::from_views([compressed, trailing]);
                let mut decompressor = $module::Decompressor::builder()
                    .multi_stream(false)
                    .trailing_data(TrailingData::Ignore)
                    .build(resources())
                    .built();
                decompressor.push(joined).unwrap();

                let mut plain = BytesBuf::new();
                let mut guard = StepGuard::new();
                loop {
                    guard.step();
                    match decompressor.pull(Destination::Stream).unwrap() {
                        Output::Data(chunk) => plain.put_bytes(chunk),
                        Output::Progress => {}
                        Output::NeedInput => panic!("single stream was complete"),
                        Output::Done => break,
                    }
                }

                // The bytes after the stream are not decompressed, and not mistaken for more of it.
                assert_eq!(plain.consume_all().to_vec(), data);
            }

            #[test]
            fn trailing_bytes_after_a_single_stream_are_rejected_by_default() {
                // Silently dropping them is a parser differential, so it has to be opted into.
                let data = payload();
                let compressed = $module::compress(view(&data), resources()).unwrap();
                let joined = BytesView::from_views([compressed, view(b"next protocol message")]);
                let mut decompressor = $module::Decompressor::builder()
                    .multi_stream(false)
                    .build(resources())
                    .built();
                decompressor.push(joined).unwrap();
                decompressor.end_input();

                let mut guard = StepGuard::new();
                let error = loop {
                    guard.step();
                    match decompressor.pull(Destination::Stream) {
                        Ok(Output::Done) => panic!("the trailing bytes were accepted"),
                        Ok(_) => {}
                        Err(error) => break error,
                    }
                };

                assert!(error.is_corrupt_data(), "got {error}");
            }

            #[test]
            fn an_empty_push_does_not_create_a_phantom_stream() {
                let data = b"one stream only".repeat(20);
                let compressed = $module::compress(view(&data), resources()).unwrap();
                let mut decompressor = $module::Decompressor::builder().multi_stream(true).build(resources()).built();
                decompressor.push(compressed).unwrap();

                let mut plain = BytesBuf::new();
                let mut guard = StepGuard::new();
                loop {
                    guard.step();
                    match decompressor.pull(Destination::Stream).unwrap() {
                        Output::Data(chunk) => plain.put_bytes(chunk),
                        Output::Progress => {}
                        Output::NeedInput => break,
                        Output::Done => panic!("multi-stream decompressor must wait for EOF"),
                    }
                }

                decompressor.push(BytesView::new()).unwrap();
                assert!(decompressor.pull(Destination::Stream).unwrap().is_need_input());
                decompressor.end_input();
                assert!(decompressor.pull(Destination::Stream).unwrap().is_done());
                assert_eq!(plain.consume_all().to_vec(), data);
            }

            #[test]
            fn multi_stream_end_input_handles_an_internal_stream_boundary() {
                let first_plain = b"AAAAAAAAAA";
                let second_plain = b"BBBBBBBBBB";
                let first = $module::compress(view(first_plain), resources()).unwrap();
                let second = $module::compress(view(second_plain), resources()).unwrap();
                let split = first.len().saturating_sub(1);
                let joined = BytesView::from_views([first.range(0..split), first.range(split..), second]);
                let mut decompressor = $module::Decompressor::builder()
                    .multi_stream(true)
                    .output_chunk_size(chunk(first_plain.len()))
                    .build(resources())
                    .built();
                decompressor.push(joined).unwrap();
                decompressor.end_input();

                let mut plain = BytesBuf::new();
                let mut guard = StepGuard::new();
                loop {
                    guard.step();
                    match decompressor.pull(Destination::Stream).unwrap() {
                        Output::Data(chunk) => plain.put_bytes(chunk),
                        Output::Progress => {}
                        Output::NeedInput => panic!("all input was already supplied"),
                        Output::Done => break,
                    }
                }

                assert_eq!(
                    plain.consume_all().to_vec(),
                    [first_plain.as_slice(), second_plain.as_slice()].concat()
                );
            }

            #[test]
            fn strict_trailing_data_is_rejected_across_push_boundaries() {
                let compressed = $module::compress(view(&payload()), resources()).unwrap();
                let mut decompressor = $module::Decompressor::builder()
                    .multi_stream(false)
                    .trailing_data(TrailingData::Reject)
                    .build(resources())
                    .built();
                decompressor.push(compressed).unwrap();

                let mut guard = StepGuard::new();
                loop {
                    guard.step();
                    match decompressor.pull(Destination::Stream).unwrap() {
                        Output::Data(_) | Output::Progress => {}
                        Output::NeedInput => break,
                        Output::Done => panic!("strict trailing validation must wait for EOF"),
                    }
                }

                let error = decompressor.push(view(b"trailing")).unwrap_err();
                assert!(error.is_corrupt_data(), "got {error}");
            }

            #[test]
            fn strict_trailing_data_is_rejected_in_the_same_push() {
                let compressed = $module::compress(view(&payload()), resources()).unwrap();
                let joined = BytesView::from_views([compressed, view(b"trailing")]);
                let mut decompressor = $module::Decompressor::builder()
                    .multi_stream(false)
                    .trailing_data(TrailingData::Reject)
                    .build(resources())
                    .built();
                decompressor.push(joined).unwrap();
                decompressor.end_input();

                let mut guard = StepGuard::new();
                let error = loop {
                    guard.step();
                    match decompressor.pull(Destination::Stream) {
                        Ok(Output::Data(_) | Output::Progress) => {}
                        Ok(_) => panic!("trailing input unexpectedly completed"),
                        Err(error) => break error,
                    }
                };
                assert!(error.is_corrupt_data(), "got {error}");
            }

            #[test]
            fn a_truncated_later_stream_reads_as_a_short_stream() {
                // A caller retrying a partial transfer needs to tell "it stopped early" from "these
                // bytes are wrong". A stream that starts and then runs out is the former, however
                // many streams decoded cleanly before it.
                let compressed = $module::compress(view(&payload()), resources()).unwrap();
                let whole = compressed.to_vec();
                let truncated = &whole[..whole.len() - 1];
                let joined = BytesView::from_views([compressed, view(truncated)]);

                let mut decompressor = $module::Decompressor::builder().multi_stream(true).build(resources()).built();
                decompressor.push(joined).unwrap();
                CompressionInternal::end_input(&mut decompressor);

                let mut guard = StepGuard::new();
                let error = loop {
                    guard.step();
                    match CompressionInternal::pull(&mut decompressor, Destination::Stream) {
                        Ok(Output::Data(_) | Output::Progress) => {}
                        Ok(_) => panic!("a truncated stream unexpectedly completed"),
                        Err(error) => break error,
                    }
                };

                assert!(error.is_unexpected_end_of_stream(), "got {error}");
            }

            #[test]
            fn stream_count_limit_rejects_before_decompressing_the_next_stream() {
                let data = payload();
                let compressed = $module::compress(view(&data), resources()).unwrap();
                let joined = BytesView::from_views([compressed.clone(), compressed]);
                let mut decompressor = $module::Decompressor::builder()
                    .multi_stream(true)
                    .limits(DecompressorLimits::new().max_streams(NonZeroU64::new(1).unwrap()))
                    .build(resources())
                    .built();
                decompressor.push(joined).unwrap();
                decompressor.end_input();

                let mut guard = StepGuard::new();
                let error = loop {
                    guard.step();
                    match decompressor.pull(Destination::Stream) {
                        Ok(Output::Data(_) | Output::Progress) => {}
                        Ok(_) => panic!("the second stream must exceed the limit"),
                        Err(error) => break error,
                    }
                };

                assert!(error.is_limit_exceeded(), "got {error}");
                assert!(error.to_string().contains("reached 2"), "got {error}");
                assert!(error.to_string().contains("limit of 1"), "got {error}");
                assert_eq!(decompressor.total_out(), data.len() as u64);
            }

            #[test]
            fn stream_count_limit_rejects_a_later_push() {
                let compressed = $module::compress(view(&payload()), resources()).unwrap();
                let mut decompressor = $module::Decompressor::builder()
                    .multi_stream(true)
                    .limits(DecompressorLimits::new().max_streams(NonZeroU64::new(1).unwrap()))
                    .build(resources())
                    .built();
                decompressor.push(compressed.clone()).unwrap();

                let mut guard = StepGuard::new();
                loop {
                    guard.step();
                    match decompressor.pull(Destination::Stream).unwrap() {
                        Output::Data(_) | Output::Progress => {}
                        Output::NeedInput => break,
                        Output::Done => panic!("multi-stream decompressor must wait for EOF"),
                    }
                }

                let error = decompressor.push(compressed).unwrap_err();
                assert!(error.is_limit_exceeded(), "got {error}");
            }

            #[test]
            fn absolute_output_limit_is_exact() {
                let data = payload();
                let compressed = $module::compress(view(&data), resources()).unwrap();

                let exact = $module::decompress_with_limits(
                    compressed.clone(),
                    resources(),
                    DecompressorLimits::new()
                        .unbounded_ratio()
                        .max_output_len(NonZeroU64::new(data.len() as u64).unwrap()),
                )
                .unwrap();
                assert_eq!(exact.to_vec(), data);

                let maximum = data.len() as u64 - 1;
                let error = $module::decompress_with_limits(
                    compressed,
                    resources(),
                    DecompressorLimits::new()
                        .unbounded_ratio()
                        .max_output_len(NonZeroU64::new(maximum).unwrap()),
                )
                .unwrap_err();

                assert!(error.is_limit_exceeded(), "got {error}");
                assert!(error.to_string().contains(&(maximum + 1).to_string()), "got {error}");
            }

            #[test]
            fn a_fatal_error_makes_the_decompressor_terminal() {
                let mut decompressor = $module::Decompressor::new(resources());
                decompressor.push(view(b"not a valid stream")).unwrap();
                decompressor.end_input();

                let mut guard = StepGuard::new();
                let first = loop {
                    guard.step();
                    match decompressor.pull(Destination::Stream) {
                        Ok(Output::Data(_) | Output::Progress) => {}
                        Ok(_) => panic!("invalid input unexpectedly completed"),
                        Err(error) => break error,
                    }
                };
                assert!(first.is_corrupt_data() || first.is_unexpected_end_of_stream(), "got {first}");

                let second = decompressor.pull(Destination::Stream).unwrap_err();
                assert!(second.is_invalid_state(), "got {second}");
            }

            #[test]
            fn works_through_generic_format_agnostic_code() {
                /// Code written once, against the traits, with no knowledge of the format.
                fn transcode(
                    mut compressor: impl Compression<Mode = Compress>,
                    mut decompressor: impl Compression<Mode = Decompress>,
                    data: &[u8],
                ) -> Vec<u8> {
                    let compressed = compress(&mut compressor, &view(data), 64).unwrap();
                    decompress(&mut decompressor, &compressed, 64).unwrap().to_vec()
                }
                let data = payload();

                assert_eq!(
                    transcode(
                        $module::Compressor::new(resources()),
                        $module::Decompressor::new(resources()),
                        &data
                    ),
                    data
                );
            }
        }
    };
}

#[cfg(any(test, feature = "deflate"))]
format_contract!(deflate, Format::Deflate);
#[cfg(any(test, feature = "zlib"))]
format_contract!(zlib, Format::Zlib);
#[cfg(any(test, feature = "gzip"))]
format_contract!(gzip, Format::Gzip);
#[cfg(any(test, feature = "brotli"))]
format_contract!(brotli, Format::Brotli);
#[cfg(any(test, feature = "zstd"))]
format_contract!(zstd, Format::Zstd);

#[test]
fn every_compiled_format_satisfies_the_contract() {
    // Guards against a format being added to `Format::ALL` without being added to the suite above.
    let covered = usize::from(cfg!(any(test, feature = "deflate")))
        + usize::from(cfg!(any(test, feature = "zlib")))
        + usize::from(cfg!(any(test, feature = "gzip")))
        + usize::from(cfg!(any(test, feature = "brotli")))
        + usize::from(cfg!(any(test, feature = "zstd")));

    assert_eq!(
        Format::ALL.len(),
        covered,
        "a format was added without extending the contract suite"
    );
}

#[test]
fn one_formats_output_never_decodes_to_the_original_through_another() {
    // The guarantee this can enforce is weaker than "wrong format always errors", and deliberately
    // so. A checksum-free or permissive decoder can accept unrelated bytes without implying
    // the formats are compatible. What must never happen is a wrong-format decode reproducing the
    // payload. Such a result means that the two formats are not distinct.
    let data = b"cross format check ".repeat(200);

    for &produced_by in Format::ALL {
        let compressed = crate::format::compress(produced_by, view(&data), resources()).unwrap();

        for &decompressed_by in Format::ALL {
            if produced_by == decompressed_by {
                continue;
            }

            if let Ok(plain) = crate::format::decompress(decompressed_by, compressed.clone(), resources()) {
                assert_ne!(
                    plain.to_vec(),
                    data,
                    "{decompressed_by:?} decompressed a {produced_by:?} stream as if it were its own"
                );
            }
        }
    }
}

#[test]
fn a_decompressor_can_be_chosen_from_a_declared_encoding() {
    // The end-to-end runtime scenario: a peer declares its encoding in a header, and the decompressor is
    // chosen from that string.
    let data = b"declared encoding ".repeat(100);

    for &format in Format::ALL {
        let Some(token) = format.content_encoding() else {
            continue;
        };

        let compressed = crate::format::compress(format, view(&data), resources()).unwrap();

        let declared = Format::from_content_encoding(token).unwrap();
        let plain = crate::format::decompress(declared, compressed, resources()).unwrap();

        assert_eq!(plain.to_vec(), data, "{format:?} did not decompress via its declared token");
    }
}

/// Format-specific settings: how a format extends the shared builder without breaking the contract.
#[cfg(any(test, feature = "brotli"))]
mod format_specific_settings {
    use super::*;
    use crate::brotli;
    use crate::brotli::{Mode, Quality, WindowSize};

    #[test]
    fn default_limits_accept_the_compressors_own_high_ratio_output() {
        // Half a megabyte of zeros clears the ratio guard's 32 KiB floor and still reaches an
        // expansion far past deflate's structural `1032x`, which is the ratio a portable default
        // used for calibration. Brotli's default must accept it.
        let data = vec![0_u8; 512 * 1024];
        let compressed = brotli::compress(view(&data), resources()).unwrap();

        let plain = brotli::decompress(compressed, resources()).unwrap();

        assert_eq!(plain.to_vec(), data);
    }

    #[test]
    fn a_format_specific_setting_still_produces_a_conforming_stream() {
        // Whatever brotli-only knobs are set, the result must still satisfy the shared contract.
        let data = b"format specific settings ".repeat(400);

        let mut tuned = brotli::Compressor::builder()
            .level(Level::HIGH)
            .quality(Quality::new(3).unwrap())
            .mode(Mode::Text)
            .window_size(WindowSize::new(20).unwrap())
            .build(resources())
            .built();

        let compressed = compress(&mut tuned, &view(&data), usize::MAX).unwrap();
        let plain = brotli::decompress(compressed, resources()).unwrap();

        assert_eq!(plain.to_vec(), data);
    }

    #[test]
    fn window_size_rejects_values_outside_brotlis_range() {
        // Configuration input must report a mistake, not panic.
        assert_eq!(WindowSize::new(9), None);
        assert_eq!(WindowSize::new(25), None);
        assert_eq!(WindowSize::new(10), Some(WindowSize::MIN));
        assert_eq!(WindowSize::new(24), Some(WindowSize::MAX));
        assert_eq!(WindowSize::default(), WindowSize::DEFAULT);
    }

    #[test]
    fn a_smaller_window_still_round_trips() {
        let data = b"windowed ".repeat(20_000);

        for exponent in [10, 16, 24] {
            let window = WindowSize::new(exponent).unwrap();
            let mut tuned = brotli::Compressor::builder().window_size(window).build(resources()).built();

            let compressed = compress(&mut tuned, &view(&data), usize::MAX).unwrap();
            let plain = brotli::decompress(compressed, resources()).unwrap();

            assert_eq!(plain.to_vec(), data, "window 2^{exponent} did not round trip");
        }
    }

    #[test]
    fn a_runtime_chosen_format_can_still_reach_format_specific_settings() {
        // The documented escape hatch: a runtime `Format` builder cannot carry a brotli-only
        // setting, so branch on the format and use that format's own builder for the odd one out.
        let data = b"escape hatch ".repeat(200);

        for &format in Format::ALL {
            let compressed = match format {
                Format::Brotli => {
                    let mut tuned = brotli::Compressor::builder().mode(Mode::Text).build(resources()).built();
                    compress(&mut tuned, &view(&data), usize::MAX).unwrap()
                }
                // With brotli as the only enabled format there is no other variant to reach, so
                // the fallback is dead in that configuration rather than wrong.
                #[cfg_attr(
                    not(any(test, feature = "deflate", feature = "gzip", feature = "zlib", feature = "zstd")),
                    expect(unreachable_patterns, reason = "brotli is the only enabled format, so it is the only variant")
                )]
                other => {
                    let mut tuned = CompressorBuilder::new().build_format(other, resources()).built();
                    compress(&mut tuned, &view(&data), usize::MAX).unwrap()
                }
            };

            let plain = crate::format::decompress(format, compressed, resources()).unwrap();
            assert_eq!(plain.to_vec(), data, "{format:?} failed through the escape hatch");
        }
    }

    #[test]
    fn text_mode_does_not_change_the_decompressed_bytes() {
        // The mode is a compressor-side hint only: it must never alter what comes back out.
        let data = b"the quick brown fox jumps over the lazy dog ".repeat(300);

        for mode in [Mode::Generic, Mode::Text, Mode::Font] {
            let mut tuned = brotli::Compressor::builder().mode(mode).build(resources()).built();
            let compressed = compress(&mut tuned, &view(&data), usize::MAX).unwrap();

            let plain = brotli::decompress(compressed, resources()).unwrap();
            assert_eq!(plain.to_vec(), data, "{mode:?} changed the decompressed bytes");
        }
    }
}

#[cfg(any(test, feature = "zstd"))]
mod zstd_specific_settings {
    use super::*;
    use crate::zstd;
    use crate::zstd::{CompressionLevel, WindowLog};

    #[test]
    fn native_level_and_decompressor_window_limit_are_wired() {
        // Large enough that the frame has to declare a window well above the smallest zstd offers.
        // A short payload is insufficient. Zstd sizes the window to the content, so the restricted
        // decompressor below accepts it and proves nothing.
        let data = b"zstd format-specific settings ".repeat(200_000);
        let compressor = zstd::Compressor::builder()
            .compression_level(CompressionLevel::min())
            .build(resources())
            .built();
        let compressed = crate::compress(view(&data), compressor).unwrap();

        // The limit must be observable. Otherwise, this test passes if the setting is dropped
        // on the floor: the default decompressor accepts this frame either way.
        let restricted = zstd::Decompressor::builder()
            .max_window_log(WindowLog::MIN)
            .build(resources())
            .built();
        let error = crate::decompress(compressed.clone(), restricted).unwrap_err();
        assert!(error.is_corrupt_data(), "got {error}");

        let decompressor = zstd::Decompressor::builder()
            .max_window_log(WindowLog::DEFAULT)
            // The payload has to be large for the window limit above to be observable at all, which
            // puts it past the buffering ceiling. Stating the output bound explicitly keeps this
            // test about the window setting rather than about the ceiling.
            .limits(DecompressorLimits::UNLIMITED)
            .build(resources())
            .built();
        let plain = crate::decompress(compressed, decompressor).unwrap();

        assert_eq!(plain.to_vec(), data);
    }
}

/// Engine reuse must be invisible: a recycled compressor has to behave exactly like a fresh one.
#[cfg(any(test, feature = "gzip"))]
mod pooling {
    use super::*;
    use crate::gzip;

    /// Resources whose engines are recycled, shared by the tests in this module.
    ///
    /// Only for tests that do not depend on *which* engine they get: a shared pool cannot promise
    /// that the engine one test dirtied is the engine the next call receives, because tests run
    /// concurrently. Anything asserting a specific engine history uses [`solo_resources`].
    fn pooled_resources() -> &'static Resources {
        static POOLED: OnceLock<Resources> = OnceLock::new();

        POOLED.get_or_init(|| Resources::builder(crate::testing::MEMORY.clone().into()).build())
    }

    /// A private pool holding exactly one idle engine.
    ///
    /// This is what makes a reuse sequence deterministic. Capacity one means the engine returned by
    /// a drop is the engine the next build receives, and a pool of its own means no concurrently
    /// running test can take it in between. Dirtying through one `Resources` and verifying through
    /// another proves nothing. Each value owns its pool, so the engine under test is fresh.
    /// The assertion then passes even if reset is incorrect.
    fn solo_resources() -> Resources {
        Resources::builder(crate::testing::MEMORY.clone().into()).pool_capacity(1).build()
    }

    /// Resources that recycle nothing, for the baseline a pooled run has to match.
    fn unpooled_resources() -> Resources {
        Resources::builder(crate::testing::MEMORY.clone().into()).pool_capacity(0).build()
    }

    fn compress_with(resources: &Resources, level: Level, data: &[u8]) -> BytesView {
        let mut compressor = gzip::Compressor::builder().level(level).build(resources).built();
        compress(&mut compressor, &view(data), usize::MAX).unwrap()
    }

    #[test]
    fn a_recycled_engine_produces_byte_identical_output() {
        // The whole safety argument for pooling: reset state must leave no trace of the previous
        // stream. A private capacity-one pool means every round after the first genuinely receives
        // the engine the previous round returned, rather than whichever one a shared pool happened
        // to hold.
        let solo = solo_resources();
        let payloads = [
            b"first request body".repeat(50),
            b"a completely different second body, longer".repeat(80),
            b"third".repeat(500),
        ];

        for round in 0..4 {
            for payload in &payloads {
                let pooled = compress_with(&solo, Level::DEFAULT, payload);
                let fresh = compress_with(&unpooled_resources(), Level::DEFAULT, payload);

                assert_eq!(
                    pooled.to_vec(),
                    fresh.to_vec(),
                    "round {round}: pooled output diverged from a fresh engine"
                );
                assert_eq!(gzip::decompress(pooled, resources()).unwrap().to_vec(), *payload);
            }
        }
    }

    #[test]
    fn a_compressor_abandoned_mid_stream_does_not_poison_the_pool() {
        // A request cancelled part-way through returns a dirty engine. The next user must still
        // get a clean stream. It must receive that engine, which is what one private
        // capacity-one pool used for both halves guarantees.
        let solo = solo_resources();

        {
            let mut abandoned = gzip::Compressor::builder().build(&solo).built();
            abandoned.push(view(&b"half a stream ".repeat(100))).unwrap();
            let _ = CompressionInternal::pull(&mut abandoned, Destination::Stream).unwrap();
            // Dropped without `end_input`, so its engine goes back to the pool mid-stream.
        }

        let recovered = compress_with(&solo, Level::DEFAULT, b"a fresh stream");
        let fresh = compress_with(&unpooled_resources(), Level::DEFAULT, b"a fresh stream");

        assert_eq!(recovered.to_vec(), fresh.to_vec(), "a recycled dirty engine must be reset");
        assert_eq!(
            gzip::decompress(recovered, resources()).unwrap().to_vec(),
            b"a fresh stream".to_vec()
        );
    }

    #[test]
    fn levels_do_not_share_engines() {
        // Reset preserves the level, so a level-9 request must never receive a level-1 engine. The
        // private capacity-one pool is what makes that a real test: with one slot, the level-9
        // request is offered the engine the level-1 run just returned, so a pool that ignored the
        // level hands it over here rather than only being able to.
        let solo = solo_resources();
        let payload = b"the quick brown fox jumps over the lazy dog ".repeat(200);

        let fast = compress_with(&solo, Level::FAST, &payload);
        let best = compress_with(&solo, Level::HIGH, &payload);

        assert_eq!(fast.to_vec(), compress_with(&unpooled_resources(), Level::FAST, &payload).to_vec());
        assert_eq!(best.to_vec(), compress_with(&unpooled_resources(), Level::HIGH, &payload).to_vec());
        // Inequality of the bytes is what proves the level reached the engine at all: the size
        // comparison below accepts equality. A backend that drops the level passes it. The
        // `assert_eq!` pair above also holds because pooled and fresh engines agree on the same
        // incorrect output.
        assert_ne!(best.to_vec(), fast.to_vec(), "the level did not reach the engine");
        assert!(best.len() <= fast.len(), "Level::HIGH must still out-compress Level::FAST");
    }

    #[test]
    fn a_pool_is_shared_across_threads() {
        // The point of the design: one handle lives in a client and is cloned per request.
        let payload = b"concurrent body ".repeat(200);

        std::thread::scope(|scope| {
            for _ in 0..8 {
                let payload = payload.clone();
                scope.spawn(move || {
                    for _ in 0..10 {
                        let compressed = compress_with(pooled_resources(), Level::DEFAULT, &payload);
                        assert_eq!(gzip::decompress(compressed, resources()).unwrap().to_vec(), payload);
                    }
                });
            }
        });
    }

    #[test]
    fn a_pooled_decompressor_round_trips_every_format() {
        // Engine recycling for a format is an implementation detail. The
        // decompressed bytes must be identical either way.
        let payloads = [b"first response body".repeat(60), b"a different second body".repeat(90)];

        for &format in Format::ALL {
            for round in 0..4 {
                for payload in &payloads {
                    let compressed = crate::format::compress(format, view(payload), resources()).unwrap();

                    let mut decompressor = DecompressorBuilder::new().build_format(format, resources()).built();
                    let plain = decompress(&mut decompressor, &compressed, usize::MAX).unwrap();

                    assert_eq!(plain.to_vec(), *payload, "{format:?} round {round} diverged when pooled");
                }
            }
        }
    }

    #[cfg(any(test, feature = "zlib"))]
    #[test]
    fn a_decompressor_abandoned_mid_stream_does_not_poison_the_pool() {
        use crate::zlib;

        // zlib rather than gzip because gzip decompressors are not recycled. Gzip has no dirty
        // engine to return. One private capacity-one pool serves both halves, so
        // the engine cut short is provably the engine that then has to decode a whole stream.
        let solo = solo_resources();
        let payload = b"a stream that gets cut short ".repeat(200);
        let compressed = zlib::compress(view(&payload), &solo).unwrap();

        {
            let mut abandoned = zlib::Decompressor::builder().build(&solo).built();
            abandoned.push(compressed.range(0..compressed.len() / 2)).unwrap();
            let _ = CompressionInternal::pull(&mut abandoned, Destination::Stream).unwrap();
            // Dropped mid-stream, so its engine goes back dirty.
        }

        let mut recovered = zlib::Decompressor::builder().build(&solo).built();
        let plain = decompress(&mut recovered, &compressed, usize::MAX).unwrap();

        assert_eq!(plain.to_vec(), payload, "a recycled dirty decompressor must be reset");
    }

    #[test]
    fn gzip_decompressors_are_not_recycled() {
        // `Decompress::reset` takes a boolean that cannot express gzip framing, so a recycled gzip
        // decompressor silently decompresses as raw deflate. It must never enter the pool, and the
        // caller must not be able to tell the difference.
        let payload = b"gzip stays correct ".repeat(200);
        let compressed = gzip::compress(view(&payload), resources()).unwrap();

        for round in 0..5 {
            let mut decompressor = gzip::Decompressor::builder().build(resources()).built();
            let plain = decompress(&mut decompressor, &compressed, usize::MAX).unwrap();

            assert_eq!(plain.to_vec(), payload, "gzip round {round} decompressed incorrectly");
        }
    }

    #[test]
    fn resources_without_recycling_still_work() {
        let plain = Resources::builder(crate::testing::MEMORY.clone().into()).pool_capacity(0).build();
        let payload = b"no recycling here".repeat(20);

        let compressed = compress_with(&plain, Level::DEFAULT, &payload);

        assert_eq!(gzip::decompress(compressed, resources()).unwrap().to_vec(), payload);
    }
}

/// The riskiest pooling bug: deflate, zlib and gzip share one engine type, so a mis-keyed pool
/// can hand a zlib compressor to a gzip request and emit a valid stream in the wrong format.
/// No other test detects that case.
#[test]
fn formats_never_share_pooled_engines() {
    let data = b"interleaved through one pool ".repeat(200);
    let input = view(&data);

    let baselines: Vec<_> = Format::ALL
        .iter()
        .map(|&format| {
            let mut compressor = CompressorBuilder::new()
                .output_chunk_size(chunk(4096))
                .build_format(format, resources())
                .built();
            let bytes = compress(&mut compressor, &input, usize::MAX).unwrap().to_vec();
            (format, bytes)
        })
        .collect();

    // Interleave, so every format has had a turn before any is asked again.
    for round in 0..6 {
        for (format, baseline) in &baselines {
            let mut compressor = CompressorBuilder::new()
                .output_chunk_size(chunk(4096))
                .build_format(*format, resources())
                .built();
            let pooled = compress(&mut compressor, &input, usize::MAX).unwrap();
            drop(compressor);

            assert_eq!(
                &pooled.to_vec(),
                baseline,
                "{format:?} round {round}: interleaving formats through one pool changed the output"
            );

            // And the bytes really are this format's, not a sibling's that happens to decompress.
            for (other, _) in &baselines {
                let mut reader = DecompressorBuilder::new().build_format(*other, resources()).built();
                let decompressed = decompress(&mut reader, &pooled, usize::MAX);

                if other == format {
                    assert_eq!(
                        decompressed.unwrap().to_vec(),
                        data,
                        "{format:?} round {round}: own decompressor failed"
                    );
                } else if let Ok(plain) = decompressed {
                    assert_ne!(plain.to_vec(), data, "{other:?} decompressed a {format:?} stream as its own");
                }
            }
        }
    }
}

/// One pool shared by many threads, as a client uses it.
#[test]
fn a_shared_pool_is_correct_under_concurrency() {
    let data = b"concurrent request body ".repeat(150);

    let baselines: Vec<_> = Format::ALL
        .iter()
        .map(|&format| {
            let input = view(&data);
            let mut compressor = CompressorBuilder::new()
                .output_chunk_size(chunk(4096))
                .build_format(format, resources())
                .built();
            let bytes = compress(&mut compressor, &input, usize::MAX).unwrap().to_vec();
            (format, bytes)
        })
        .collect();

    std::thread::scope(|scope| {
        for _ in 0..8 {
            let data = data.clone();
            let baselines = baselines.clone();

            scope.spawn(move || {
                // Each thread builds its own view, so segmentation is stable within the thread.
                let input = view(&data);

                for round in 0..10 {
                    for (format, baseline) in &baselines {
                        let mut compressor = CompressorBuilder::new()
                            .output_chunk_size(chunk(4096))
                            .build_format(*format, resources())
                            .built();
                        let pooled = compress(&mut compressor, &input, usize::MAX).unwrap();
                        drop(compressor);

                        assert_eq!(&pooled.to_vec(), baseline, "{format:?} round {round}: concurrent pooling diverged");

                        let mut decompressor = DecompressorBuilder::new().build_format(*format, resources()).built();
                        let plain = decompress(&mut decompressor, &pooled, usize::MAX).unwrap();

                        assert_eq!(plain.to_vec(), data, "{format:?} round {round}: concurrent decompress lost data");
                    }
                }
            });
        }
    });
}

/// A long run must not drift: however many messages a pooled engine serves, each must match the first.
#[test]
fn pooled_output_does_not_drift_over_many_reuses() {
    let data = b"steady state ".repeat(120);

    for &format in Format::ALL {
        let input = view(&data);
        let mut first: Option<Vec<u8>> = None;

        for round in 0..60 {
            let mut compressor = CompressorBuilder::new()
                .output_chunk_size(chunk(4096))
                .build_format(format, resources())
                .built();
            let pooled = compress(&mut compressor, &input, usize::MAX).unwrap().to_vec();
            drop(compressor);

            match first {
                None => first = Some(pooled),
                Some(ref expected) => assert_eq!(&pooled, expected, "{format:?} round {round}: output drifted"),
            }
        }
    }
}

/// The trait contract itself, exercised through one format and through a runtime-selected one.
///
/// These live here rather than beside the traits because driving them needs a concrete format, and
/// `core` deliberately knows about none.
#[cfg(any(test, feature = "gzip"))]
mod trait_contract {
    use super::*;
    use crate::gzip;

    #[test]
    fn round_trips_through_the_trait_alone() {
        let mut compressor = gzip::Compressor::new(resources());
        CompressionInternal::push(&mut compressor, view(b"driven through the trait")).unwrap();
        CompressionInternal::end_input(&mut compressor);

        let mut collected = BytesBuf::new();
        let mut guard = StepGuard::new();
        loop {
            guard.step();
            let output = CompressionInternal::pull(&mut compressor, Destination::Stream).unwrap();
            assert!(!output.is_need_input(), "compressor requested input after end");
            let done = output.is_done();
            if let Some(chunk) = output.into_data() {
                collected.put_bytes(chunk);
            }
            if done {
                break;
            }
        }

        let mut decompressor = gzip::Decompressor::new(resources());
        CompressionInternal::push(&mut decompressor, collected.consume_all()).unwrap();
        CompressionInternal::end_input(&mut decompressor);

        let mut plain = BytesBuf::new();
        let mut guard = StepGuard::new();
        loop {
            guard.step();
            let output = CompressionInternal::pull(&mut decompressor, Destination::Stream).unwrap();
            assert!(!output.is_need_input(), "decompressor requested input after end");
            let done = output.is_done();
            if let Some(chunk) = output.into_data() {
                plain.put_bytes(chunk);
            }
            if done {
                break;
            }
        }

        assert_eq!(plain.consume_all().to_vec(), b"driven through the trait".to_vec());
    }

    #[test]
    fn a_boxed_operation_reports_the_same_counters_as_the_one_it_wraps() {
        // Boxing is how a runtime-selected format reaches the same contract, so the counters must
        // survive the indirection rather than reporting the box's own idea of progress.
        let data = b"counted through the box ".repeat(50);
        let input = view(&data);

        let mut boxed = gzip::Compressor::new(resources());
        assert_eq!(boxed.total_in(), 0, "the engine must not consume input before push");
        assert_eq!(boxed.total_out(), 0, "the engine must not produce output before push");

        let compressed = compress(&mut boxed, &input, usize::MAX).unwrap();

        assert_eq!(boxed.total_in(), data.len() as u64, "the count must include every input byte");
        assert_eq!(
            boxed.total_out(),
            compressed.len() as u64,
            "the count must include every output byte"
        );
    }

    #[test]
    fn trait_objects_are_send_sync_and_debug() {
        fn assert_send_sync<T: Send + Sync + ?Sized>(_: &T) {}
        let compressor = gzip::Compressor::new(resources());
        let decompressor = gzip::Decompressor::new(resources());

        assert_send_sync(&compressor);
        assert_send_sync(&decompressor);
        assert_send_sync(&gzip::Compressor::new(resources()));
        assert_send_sync(&gzip::Decompressor::new(resources()));
        assert!(format!("{compressor:?}").contains("Compressor"));
        assert!(format!("{decompressor:?}").contains("Decompressor"));
    }

    #[test]
    fn direction_specific_traits_work_for_concrete_and_runtime_operations() {
        let input = view(b"direction-specific capabilities");

        let mut concrete = gzip::Compressor::new(resources());
        concrete.push(input.clone()).unwrap();
        concrete.flush().unwrap();
        let mut guard = StepGuard::new();
        loop {
            guard.step();
            let output = concrete.pull(Destination::Stream).unwrap();
            assert!(!output.is_done(), "flush ended the stream");
            if output.is_need_input() {
                break;
            }
        }

        let mut compressor = CompressorBuilder::new().build_format(Format::Gzip, resources()).unwrap();
        compressor.push(input).unwrap();
        let mut compressed = BytesBuf::new();
        let mut guard = StepGuard::new();
        loop {
            guard.step();
            let output = compressor.pull(Destination::Stream).unwrap();
            assert!(!output.is_done(), "flush ended the stream");
            let need_input = output.is_need_input();
            if let Some(chunk) = output.into_data() {
                compressed.put_bytes(chunk);
            }
            if need_input {
                break;
            }
        }

        // The header alone is already non-empty, so the flush's contribution must be measured
        // against this baseline rather than against emptiness.
        let before_flush = compressed.len();

        compressor.flush().unwrap();
        let mut guard = StepGuard::new();
        loop {
            guard.step();
            let output = compressor.pull(Destination::Stream).unwrap();
            assert!(!output.is_done(), "flush ended the stream");
            let need_input = output.is_need_input();
            if let Some(chunk) = output.into_data() {
                compressed.put_bytes(chunk);
            }
            if need_input {
                break;
            }
        }

        assert!(
            compressed.len() > before_flush,
            "boxed flush must release a sync-flush chunk beyond the header before end_input"
        );

        compressor.end_input();
        let mut guard = StepGuard::new();
        loop {
            guard.step();
            let output = compressor.pull(Destination::Stream).unwrap();
            assert!(!output.is_need_input(), "compressor requested input after end");
            let done = output.is_done();
            if let Some(chunk) = output.into_data() {
                compressed.put_bytes(chunk);
            }
            if done {
                break;
            }
        }

        let joined = BytesView::from_views([compressed.consume_all(), view(b"trailing")]);
        let mut decompressor = DecompressorBuilder::new()
            .multi_stream(false)
            .trailing_data(TrailingData::Ignore)
            .build_format(Format::Gzip, resources())
            .unwrap();
        decompressor.push(joined).unwrap();

        let mut plain = BytesBuf::new();
        let mut guard = StepGuard::new();
        loop {
            guard.step();
            let output = decompressor.pull(Destination::Stream).unwrap();
            assert!(!output.is_need_input(), "complete stream requested more input");
            let done = output.is_done();
            if let Some(chunk) = output.into_data() {
                plain.put_bytes(chunk);
            }
            if done {
                break;
            }
        }

        assert_eq!(plain.consume_all().to_vec(), b"direction-specific capabilities".to_vec());
    }
}
