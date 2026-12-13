// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Benchmark-only access to isolated implementation primitives.

use crate::config::RecordEnding;
use crate::emit;

/// Which runtime-selected kernels this process can actually reach.
///
/// x86 kernels use runtime CPU detection; `AArch64` kernels require a
/// little-endian target with NEON enabled. A measurement must record its arm.
/// This matters most under Valgrind, which emulates the guest CPU and answers
/// `CPUID` itself: a profiled run can silently take the scalar fallback while
/// the host it runs on supports everything.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DispatchArm {
    avx2: bool,
    bmi2: bool,
    neon: bool,
}

impl DispatchArm {
    #[cfg(any(test, not(any(target_arch = "x86", target_arch = "x86_64"))))]
    const SCALAR: Self = Self::new(false, false);

    const fn new(avx2: bool, bmi2: bool) -> Self {
        Self { avx2, bmi2, neon: false }
    }

    #[cfg(any(test, target_arch = "x86"))]
    const fn avx2_only(avx2: bool) -> Self {
        Self::new(avx2, false)
    }

    /// Whether the AVX2 structural scans are reachable.
    ///
    /// Gates the plain and quoted structural kernels.
    #[must_use]
    pub const fn avx2(self) -> bool {
        self.avx2
    }

    /// Whether BMI2 is reachable.
    ///
    /// With `avx2`, gates the fused packed owned-record materializer.
    #[must_use]
    pub const fn bmi2(self) -> bool {
        self.bmi2
    }

    /// Whether the target enables the little-endian `AArch64` NEON kernels.
    #[must_use]
    pub const fn neon(self) -> bool {
        self.neon
    }

    /// A short stable name for this arm, for recording beside a measurement.
    ///
    /// The names are `avx2+bmi2`, `avx2`, `neon` and `scalar`; `bmi2` alone
    /// reaches no kernel this crate has, so it is reported as `scalar`.
    #[must_use]
    pub const fn name(self) -> &'static str {
        if self.neon {
            return "neon";
        }
        match (self.avx2, self.bmi2) {
            (true, true) => "avx2+bmi2",
            (true, false) => "avx2",
            _ => "scalar",
        }
    }
}

/// Detect the kernels reachable from this process, on this CPU.
///
/// Call it from inside a profiled binary; calling it from the harness that
/// spawns one answers for the wrong CPU.
#[must_use]
pub fn dispatch_arm() -> DispatchArm {
    #[cfg(target_arch = "x86_64")]
    {
        DispatchArm::new(crate::search::avx2_available(), crate::search::bmi2_available())
    }
    #[cfg(target_arch = "x86")]
    {
        DispatchArm::avx2_only(crate::search::avx2_available())
    }
    #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
    {
        let mut arm = DispatchArm::SCALAR;
        arm.neon = cfg!(all(target_arch = "aarch64", target_feature = "neon", target_endian = "little"));
        arm
    }
}

/// Count structural bytes with the scalar scanner.
#[must_use]
pub fn scan_scalar(input: &[u8], delimiter: u8, quote: u8, record_ending: u8) -> usize {
    crate::search::count3_scalar(delimiter, quote, record_ending, input)
}

/// Count structural bytes with the scanner selected for this target.
#[must_use]
pub fn scan_selected(input: &[u8], delimiter: u8, quote: u8, record_ending: u8) -> usize {
    crate::search::count3(delimiter, quote, record_ending, input)
}

/// Test the necessary-quoting predicate at a record ending.
///
/// Dispatches by field width exactly as emission does for every dialect other
/// than the default one, so this is the arm such an encode would take. The
/// default format runs [`needs_csv_quotes`] instead.
// LLVM loses these inline counters when it combines coverage from test binaries.
#[cfg_attr(not(coverage_nightly), inline(always))]
#[cfg_attr(coverage_nightly, inline(never))]
#[expect(clippy::inline_always, reason = "inlining hoists SIMD splats out of benchmark loops")]
#[must_use]
pub fn needs_quotes(record_ending: RecordEnding, field: &[u8]) -> bool {
    emit::benchmark_needs_quotes(record_ending, field)
}

/// Test the default-format quoting predicate.
///
/// This is the predicate emission runs for every field under the default
/// `FormatOptions::CSV` dialect with necessary quoting, in place of
/// [`needs_quotes`].
#[cfg_attr(not(coverage_nightly), inline(always))]
#[cfg_attr(coverage_nightly, inline(never))]
#[expect(clippy::inline_always, reason = "inlining hoists SIMD splats out of benchmark loops")]
#[must_use]
pub fn needs_csv_quotes(field: &[u8]) -> bool {
    emit::benchmark_needs_csv_quotes(field)
}

/// Test the necessary-quoting predicate through its SIMD-block scan.
///
/// Correct at any width, so a sweep can price it below the width emission
/// would actually choose it at.
#[cfg_attr(not(coverage_nightly), inline(always))]
#[cfg_attr(coverage_nightly, inline(never))]
#[expect(clippy::inline_always, reason = "inlining hoists SIMD splats out of benchmark loops")]
#[must_use]
pub fn needs_quotes_blocks(record_ending: RecordEnding, field: &[u8]) -> bool {
    emit::benchmark_needs_quotes_blocks(record_ending, field)
}

/// Test the necessary-quoting predicate through its word-at-a-time scan.
///
/// Correct at any width, so a sweep can price it above the width emission
/// would actually choose it at.
#[cfg_attr(not(coverage_nightly), inline(always))]
#[cfg_attr(coverage_nightly, inline(never))]
#[expect(clippy::inline_always, reason = "inlining hoists SIMD splats out of benchmark loops")]
#[must_use]
pub fn needs_quotes_words(record_ending: RecordEnding, field: &[u8]) -> bool {
    emit::benchmark_needs_quotes_words(record_ending, field)
}

/// Escape an unquoted field using the shipped unquoted-escape path.
pub fn unquoted_escape(output: &mut Vec<u8>, field: &[u8]) {
    emit::benchmark_unquoted_escape(output, field);
}

/// Repeatedly escape one double-quoted field into reusable storage.
#[must_use]
pub fn escape_double_quote(field: &[u8], repetitions: usize) -> usize {
    emit::benchmark_escape_double_quote(field, repetitions)
}

/// Split a default-format document into `chunks` chunks with the boundary
/// scan every parallel path runs.
///
/// Every segment is summarized on the calling thread, and each boundary is
/// published as it would be for the workers.
///
/// Returns the number of chunks found and the record number the document
/// ends at.
#[cfg(any(test, feature = "parallel"))]
#[must_use]
pub fn parallel_boundaries(input: &[u8], chunks: usize) -> (usize, u64) {
    crate::parallel::split::benchmark_boundaries(input, chunks)
}

/// Digest a source as every index build does, on the calling thread while a
/// parallel build's workers index.
#[cfg(any(test, feature = "index"))]
#[must_use]
pub fn index_hash(source: &[u8]) -> [u8; 16] {
    crate::index::benchmark_hash(source)
}

/// Build an index with an explicit worker count and return its record count.
///
/// # Errors
///
/// Returns a parsing or worker-creation error.
#[cfg(all(any(test, feature = "index"), any(test, feature = "parallel")))]
pub fn index_build(source: &[u8], threads: usize) -> Result<usize, crate::Error> {
    crate::index::benchmark_build(source, threads)
}

/// What a parallel index build's workers hand the serial stitch that
/// assembles the finished positions.
#[cfg(all(any(test, feature = "index"), any(test, feature = "parallel")))]
#[derive(Debug)]
pub struct IndexStitch(crate::index::BenchmarkStitch);

/// Index a default-format source in `chunks` chunks, as a parallel build's
/// workers would, on the calling thread.
///
/// # Errors
///
/// Returns the first error the source holds.
#[cfg(all(any(test, feature = "index"), any(test, feature = "parallel")))]
pub fn index_stitch_input(source: &[u8], chunks: usize) -> Result<IndexStitch, crate::Error> {
    crate::index::benchmark_stitch_input(source, chunks).map(IndexStitch)
}

/// Assemble the finished positions from an [`IndexStitch`], returning their
/// size in bytes.
#[cfg(all(any(test, feature = "index"), any(test, feature = "parallel")))]
#[must_use]
pub fn index_stitch(input: &IndexStitch) -> usize {
    crate::index::benchmark_stitch(&input.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(all(any(test, feature = "index"), any(test, feature = "parallel")))]
    #[test]
    #[cfg_attr(
        miri,
        ignore = "native benchmark scheduling; parser and index ownership paths have direct Miri tests"
    )]
    fn index_benchmarks_preserve_requested_worker_and_chunk_counts() {
        let source = b"x,y\n".repeat(4096);
        for requested in [2, 3, 4] {
            assert_eq!(index_build(&source, requested).unwrap(), 4096);
            assert_eq!(crate::index::benchmark_work_for_testing().0, requested);
            let input = index_stitch_input(&source, requested).unwrap();
            assert_eq!(crate::index::benchmark_work_for_testing().1, requested);
            assert!(index_stitch(&input) > 0);
        }
    }

    #[test]
    fn dispatch_arm_names() {
        assert_eq!(
            DispatchArm::new(true, true),
            DispatchArm {
                avx2: true,
                bmi2: true,
                neon: false,
            }
        );
        assert_eq!(
            DispatchArm::avx2_only(true),
            DispatchArm {
                avx2: true,
                bmi2: false,
                neon: false,
            }
        );
        assert_eq!(DispatchArm::avx2_only(false), DispatchArm::SCALAR);
        assert_eq!(
            DispatchArm {
                avx2: true,
                bmi2: true,
                neon: false,
            }
            .name(),
            "avx2+bmi2"
        );
        assert_eq!(
            DispatchArm {
                avx2: true,
                bmi2: false,
                neon: false,
            }
            .name(),
            "avx2"
        );
        assert_eq!(
            DispatchArm {
                avx2: false,
                bmi2: true,
                neon: false,
            }
            .name(),
            "scalar"
        );
        assert_eq!(
            DispatchArm {
                avx2: false,
                bmi2: false,
                neon: false,
            }
            .name(),
            "scalar"
        );
        assert_eq!(
            DispatchArm {
                avx2: false,
                bmi2: false,
                neon: true
            }
            .name(),
            "neon"
        );
        let arm = dispatch_arm();
        let _ = (arm.avx2(), arm.bmi2(), arm.neon());
    }
}
