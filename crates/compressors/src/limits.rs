// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::num::{NonZeroU32, NonZeroU64};

use crate::error::{Error, Result};

/// Cumulative output below this size is never rejected by the ratio guard.
///
/// A container carries a fixed header and trailer, and a short stream's compressed form can easily
/// be larger than its payload. Without a floor, a valid two-byte stream can look like an
/// infinitely bad expansion ratio and be rejected. 32 KiB is far below any size at which a
/// decompression bomb becomes a memory-exhaustion risk.
const RATIO_FLOOR_BYTES: u64 = 32 * 1024;

/// The cap the buffering conveniences put on total decompressed output.
///
/// A ratio bound cannot tell a bomb from legitimate highly-compressible data, so an absolute cap is
/// what actually bounds untrusted input. It applies where the crate accumulates a complete result:
/// each format's `decompress` and `decompress_with_limits`, and the same pair on
/// [`Format`][crate::format::Format]. These paths let a decompression bomb exhaust the caller's
/// memory. A decompressor driven incrementally returns each chunk to the caller. A cumulative
/// bound can reject long streams even when the caller does not retain earlier chunks.
///
/// 64 MiB is a policy guardrail for the common case, not a universal safety guarantee: a server
/// decompressing many bodies at once still has to bound its own concurrency. A caller who buffers
/// more, or less, passes explicit [`DecompressorLimits`] to `decompress_with_limits`.
#[cfg(not(test))]
pub(crate) const DEFAULT_MAX_OUTPUT_LEN: u64 = SHIPPED_MAX_OUTPUT_LEN;

/// The shipped cap is [`SHIPPED_MAX_OUTPUT_LEN`]. See its definition for the purpose of this cap.
///
/// Lowered to 1 MiB for the crate's own tests. Every case that has to cross this bound builds a
/// payload derived from it, so the shipped value costs the suite a 64 MiB allocation per such case
/// and one brotli compression of that size, for no added confidence. Those tests determine
/// that the bound is applied, resolved and overridden correctly, and none of that depends on its
/// magnitude. They state the bound through this constant rather than a literal, so they follow it
/// down.
#[cfg(test)]
pub(crate) const DEFAULT_MAX_OUTPUT_LEN: u64 = 1024 * 1024;

/// What a real build caps buffered output at, named separately from [`DEFAULT_MAX_OUTPUT_LEN`] so
/// that a test build, which lowers that constant, can still assert the documented figure.
pub(crate) const SHIPPED_MAX_OUTPUT_LEN: u64 = 64 * 1024 * 1024;

/// The cap the buffering conveniences put on concatenated stream count.
///
/// Each stream costs engine setup that its own payload need not pay for, so a buffered input of
/// many tiny members amplifies work out of proportion to its size. Like the output cap this binds
/// only where output accumulates: formats that treat concatenated members as one logical stream are
/// used incrementally for exactly the block-oriented archive workloads that run to many thousands
/// of members, and those must keep passing through.
///
/// The rule the number encodes: comfortably above any plausible count for a single buffered HTTP
/// body, and far enough below an archive's member count that the two cases stay distinguishable. It
/// is a policy guardrail chosen for that separation rather than a measured threshold.
pub(crate) const DEFAULT_MAX_STREAMS: u64 = 1024;

/// Bounds on how much data decompression can produce.
///
/// Compressed data can expand by orders of magnitude, so a decompressor pointed at untrusted input is a
/// memory-exhaustion vector.
///
/// This type carries *overrides*, not values. Each bound starts unset, meaning the format applies
/// its own default. The only bound a format sets is the ratio, because the formats differ by orders
/// of magnitude in what they can legitimately produce:
///
/// | Format | Default ratio bound | Why |
/// |---|---|---|
/// | `deflate`, `zlib`, `gzip` | `1100x` | Deflate cannot expand beyond about `1032x`. This limit is structural. |
/// | `brotli` | none | brotli has no structural ceiling, so any ratio bound rejects sufficiently compressible legitimate data |
/// | `zstd` | `250 000x` | zstd has no structural ceiling either, so this is a very loose coarse backstop rather than a bound derived from the format |
///
/// Total output and stream count are not bounded by default, because a decompressor hands each
/// chunk straight back and a stream of any length passes through it in bounded memory. The
/// functions that buffer a complete result add fallback limits. These functions are each format's
/// `decompress` and `decompress_with_limits`, and the same pair on [`Format`][crate::format::Format].
/// They add a 64 MiB output
/// cap and a 1024 stream cap to whichever of those bounds the caller left unset.
///
/// Each setter accepts only a non-zero bound. Use the corresponding explicitly named `unbounded_*`
/// method to remove one bound, including any format default or buffering fallback.
///
/// # Security
///
/// A ratio bound is a coarse backstop, not real protection: in a format with no structural
/// expansion ceiling it cannot separate a bomb from legitimate highly-compressible data. What
/// bounds untrusted input is an absolute cap on what you buffer. Set
/// [`max_output_len`][Self::max_output_len] to whatever the caller can afford whenever it
/// accumulates decompressed output itself.
///
/// # Examples
///
/// ```
/// use std::num::{NonZeroU32, NonZeroU64};
///
/// use compressors::DecompressorLimits;
///
/// // Tighten the shared 64 MiB cap to what this caller can actually buffer.
/// let untrusted =
///     DecompressorLimits::new().max_output_len(NonZeroU64::new(16 * 1024 * 1024).unwrap());
///
/// // Or override every bound.
/// let strict = DecompressorLimits::new()
///     .max_ratio(NonZeroU32::new(50).unwrap())
///     .max_output_len(NonZeroU64::new(1024 * 1024).unwrap())
///     .max_streams(NonZeroU64::new(16).unwrap());
///
/// // Remove only the ratio guard, keeping the output and stream caps.
/// let no_ratio = strict.unbounded_ratio();
/// # let _ = (untrusted, no_ratio);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DecompressorLimits {
    ratio: Option<NonZeroU32>,
    output_len: Option<NonZeroU64>,
    streams: Option<NonZeroU64>,
}

impl DecompressorLimits {
    /// Overrides nothing: every bound is left to the format's own default.
    ///
    /// This is what [`Default`] returns.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            ratio: None,
            output_len: None,
            streams: None,
        }
    }

    /// Removes every bound and overrides all format defaults.
    ///
    /// # Security
    ///
    /// Only use this when the compressed data comes from a source you trust to the same degree you
    /// trust your own process. It removes the caps that whole-buffer functions apply,
    /// so a decompression bomb passed to one of those will consume memory until the allocator gives
    /// up. Driving a decompressor directly still hands back one bounded chunk at a time, and there
    /// the risk is only what the consumer chooses to keep.
    pub const UNLIMITED: Self = Self {
        ratio: Some(NonZeroU32::MAX),
        output_len: Some(NonZeroU64::MAX),
        streams: Some(NonZeroU64::MAX),
    };

    /// Bounds the ratio of decompressed to compressed bytes.
    ///
    /// The ratio is only enforced once cumulative output exceeds 32 KiB, so small streams are never
    /// rejected for the fixed overhead of their container.
    ///
    /// [`NonZeroU32::MAX`] represents an unbounded ratio. Prefer
    /// [`unbounded_ratio`][Self::unbounded_ratio] when removing the bound so that intent is explicit.
    #[must_use]
    pub const fn max_ratio(mut self, ratio: NonZeroU32) -> Self {
        self.ratio = Some(ratio);
        self
    }

    /// Removes the ratio bound, overriding the format's default.
    #[must_use]
    pub const fn unbounded_ratio(mut self) -> Self {
        self.ratio = Some(NonZeroU32::MAX);
        self
    }

    /// Bounds the total decompressed size, in bytes.
    ///
    /// This bound protects a caller that buffers output. It takes a [`NonZeroU64`] because a zero
    /// bound rejects every stream. Rejecting every stream is not a useful decompression limit.
    ///
    /// [`NonZeroU64::MAX`] represents an unbounded output length. Prefer
    /// [`unbounded_output_len`][Self::unbounded_output_len] when removing the bound so that intent is
    /// explicit.
    #[must_use]
    pub const fn max_output_len(mut self, bytes: NonZeroU64) -> Self {
        self.output_len = Some(bytes);
        self
    }

    /// Removes the total size bound, including the buffering conveniences' default cap.
    ///
    /// Only remove this bound when the caller can safely retain the entire decompressed output.
    #[must_use]
    pub const fn unbounded_output_len(mut self) -> Self {
        self.output_len = Some(NonZeroU64::MAX);
        self
    }

    /// Bounds how many compressed streams can be decompressed from one input.
    ///
    /// One independently framed compressed stream costs one count. A gzip member is one such
    /// stream, so a file of concatenated members costs one per member even though multi-stream mode
    /// joins them into one logical output. The same rule applies to concatenated zstd frames.
    ///
    /// This limits work that produces little or no output, such as a file containing millions of
    /// empty gzip members.
    ///
    /// [`NonZeroU64::MAX`] represents an unbounded stream count. Prefer
    /// [`unbounded_streams`][Self::unbounded_streams] when removing the bound so that intent is explicit.
    #[must_use]
    pub const fn max_streams(mut self, streams: NonZeroU64) -> Self {
        self.streams = Some(streams);
        self
    }

    /// Removes the stream-count bound, including the buffering conveniences' default cap.
    #[must_use]
    pub const fn unbounded_streams(mut self) -> Self {
        self.streams = Some(NonZeroU64::MAX);
        self
    }

    /// Fills bounds that are unset in `self` from `fallbacks`.
    ///
    /// Explicit bounds and explicit removals in `self` take precedence. This lets a higher-level
    /// API provide safe defaults without replacing a caller's format-specific choices.
    #[must_use]
    pub const fn with_fallbacks(mut self, fallbacks: Self) -> Self {
        if self.ratio.is_none() {
            self.ratio = fallbacks.ratio;
        }

        if self.output_len.is_none() {
            self.output_len = fallbacks.output_len;
        }

        if self.streams.is_none() {
            self.streams = fallbacks.streams;
        }

        self
    }

    /// Adds the bounds an API that buffers a whole result needs, wherever the caller left them open.
    ///
    /// A decompressor that hands each chunk back keeps nothing, so it carries no cumulative bounds
    /// and a stream of any length passes through it. The conveniences that accumulate are a
    /// different proposition: what they produce is what the caller holds, so they apply the shared
    /// caps. Only unset bounds are filled. An explicit value or an explicit
    /// removal is the caller's decision and survives untouched.
    pub(crate) const fn for_buffered_output(mut self) -> Self {
        if self.output_len.is_none() {
            self.output_len = NonZeroU64::new(DEFAULT_MAX_OUTPUT_LEN);
        }

        if self.streams.is_none() {
            self.streams = NonZeroU64::new(DEFAULT_MAX_STREAMS);
        }

        self
    }

    /// The additional bounds for a caller that buffers all decompressor output.
    ///
    /// Each is `Some` only when the caller left that bound unset, in which case the shared default
    /// stands in. An explicit value or an explicit
    /// [`UNLIMITED`][DecompressorLimits::UNLIMITED] is the caller's decision. The
    /// decompressor already enforces it, so nothing is added on top.
    ///
    /// Both travel together in one value on purpose. They were once two separate accessors, and
    /// the entry point that retrofits them onto an already-built decompressor picked up the output
    /// half and kept no stream bound. The stream cap covers many tiny members. Each member costs
    /// engine setup while producing almost no output.
    #[cfg_attr(
        not(any(test, any_format)),
        expect(dead_code, reason = "only a decompressor's pump carries these, and no format is enabled")
    )]
    pub(crate) const fn buffered_fallbacks(self) -> BufferedFallbacks {
        BufferedFallbacks {
            output_len: match self.output_len {
                None => NonZeroU64::new(DEFAULT_MAX_OUTPUT_LEN),
                Some(_) => None,
            },
            streams: match self.streams {
                None => NonZeroU64::new(DEFAULT_MAX_STREAMS),
                Some(_) => None,
            },
        }
    }

    /// Applies these overrides on top of a format's defaults.
    #[cfg_attr(
        not(any(test, any_format)),
        expect(dead_code, reason = "only the decompressors resolve and enforce bounds, and no format is enabled")
    )]
    pub(crate) fn resolve(self, defaults: FormatLimits) -> FormatLimits {
        FormatLimits {
            ratio: match self.ratio {
                None => defaults.ratio,
                Some(NonZeroU32::MAX) => None,
                Some(ratio) => Some(ratio.get()),
            },
            output_len: match self.output_len {
                None => defaults.output_len,
                Some(NonZeroU64::MAX) => None,
                Some(output_len) => Some(output_len.get()),
            },
            streams: match self.streams {
                None => defaults.streams,
                Some(NonZeroU64::MAX) => None,
                Some(streams) => Some(streams.get()),
            },
        }
    }
}

/// The bounds added on top of a decompressor's own for a caller that buffers the whole result.
///
/// One value rather than two accessors so a caller that applies these cannot pick up one bound and
/// silently drop the other.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct BufferedFallbacks {
    /// Stands in for an unset total-output bound.
    pub(crate) output_len: Option<NonZeroU64>,

    /// Stands in for an unset concatenated-stream bound.
    pub(crate) streams: Option<NonZeroU64>,
}

/// A format's bounds after applying the caller overrides.
///
/// Private: formats declare their defaults as constants of this type, and the decompressors enforce it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FormatLimits {
    ratio: Option<u32>,
    output_len: Option<u64>,
    streams: Option<u64>,
}

#[cfg_attr(
    not(any(test, any_format)),
    expect(dead_code, reason = "only the decompressors resolve and enforce bounds, and no format is enabled")
)]
impl FormatLimits {
    /// Declares a format's default bounds.
    pub(crate) const fn new(max_ratio: Option<u32>, max_output_len: Option<u64>, max_streams: Option<u64>) -> Self {
        Self {
            ratio: max_ratio,
            output_len: max_output_len,
            streams: max_streams,
        }
    }

    /// Fails if the totals so far violate either bound.
    pub(crate) fn check(self, input_len: u64, output_len: u64, streams: u64) -> Result<()> {
        if let Some(max) = self.output_len
            && output_len > max
        {
            return Err(Error::output_limit_exceeded(output_len, max));
        }

        if let Some(ratio) = self.ratio
            && output_len > RATIO_FLOOR_BYTES
            && output_len > input_len.saturating_mul(u64::from(ratio))
        {
            return Err(Error::ratio_limit_exceeded(input_len, output_len, ratio));
        }

        if let Some(max) = self.streams
            && streams > max
        {
            return Err(Error::stream_limit_exceeded(streams, max));
        }

        Ok(())
    }

    /// The output still allowed by the configured bound, if there is one.
    // A mutant that answers a small constant is not wrong, only slow: it shrinks the slice the pump
    // offers the engine without changing which bytes are produced or where `check` rejects, so
    // every drain loop needs one step per byte and mutation testing records a timeout instead of a
    // verdict. `check` is what enforces the bound, and its mutants are caught.
    pub(crate) fn remaining_output(self, output_len: u64) -> Option<u64> {
        self.output_len.map(|maximum| maximum.saturating_sub(output_len))
    }

    #[cfg_attr(
        not(any(test, any_format)),
        expect(dead_code, reason = "no decompression engine reads the stream limit when no format is enabled")
    )]
    pub(crate) fn max_streams(self) -> Option<u64> {
        self.streams
    }
}

#[cfg_attr(coverage_nightly, coverage(off))]
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ratio_and_stream_limit_diagnostics_keep_counts() {
        let output = RATIO_FLOOR_BYTES + 17;
        let input = output / 3;
        let ratio = FormatLimits::new(Some(2), None, None).check(input, output, 0).unwrap_err();
        assert_eq!(
            ratio.to_string(),
            format!("decompressed output reached {output} bytes from {input} compressed bytes, exceeding the expansion limit of 2x")
        );
        let limits = FormatLimits::new(None, None, Some(2));
        limits.check(0, 0, 2).unwrap();
        assert_eq!(
            limits.check(0, 0, 3).unwrap_err().to_string(),
            "decoded stream count reached 3, exceeding the limit of 2"
        );
    }

    #[test]
    fn the_shared_defaults_are_the_documented_values() {
        // Pinned as literals rather than by reference to the constants, so moving either one is a
        // deliberate edit here and there. The documentation table that quotes these numbers
        // cannot drift away from them unnoticed. Asserted against the shipped constant because this
        // is a test build, where `DEFAULT_MAX_OUTPUT_LEN` is deliberately lowered.
        assert_eq!(SHIPPED_MAX_OUTPUT_LEN, 64 * 1024 * 1024, "the shared output cap is 64 MiB");
        assert_eq!(DEFAULT_MAX_STREAMS, 1024, "the shared stream cap is 1024");
        assert_eq!(DEFAULT_MAX_OUTPUT_LEN, 1024 * 1024, "test builds lower the output cap to 1 MiB");
    }

    #[test]
    fn buffering_fills_only_the_bounds_the_caller_left_open() {
        // The trap this guards: a caller who overrides one bound must not silently lose the others.
        let ratio_only = DecompressorLimits::new().max_ratio(ratio(7)).for_buffered_output();

        assert_eq!(ratio_only.resolve(ALL_BOUNDS).output_len, Some(DEFAULT_MAX_OUTPUT_LEN));
        assert_eq!(ratio_only.resolve(ALL_BOUNDS).streams, Some(DEFAULT_MAX_STREAMS));
        assert_eq!(ratio_only.resolve(ALL_BOUNDS).ratio, Some(7), "the caller's own bound survives");

        let with_ratio_fallback = DecompressorLimits::new().with_fallbacks(DecompressorLimits::new().max_ratio(ratio(11)));
        assert_eq!(with_ratio_fallback.resolve(ALL_BOUNDS).ratio, Some(11));
    }

    #[test]
    fn buffering_leaves_an_explicit_choice_alone() {
        let chosen = DecompressorLimits::new()
            .max_output_len(NonZeroU64::new(99).unwrap())
            .max_streams(NonZeroU64::new(3).unwrap())
            .for_buffered_output();

        assert_eq!(
            chosen.resolve(ALL_BOUNDS).output_len,
            Some(99),
            "an explicit cap is not overwritten"
        );
        assert_eq!(chosen.resolve(ALL_BOUNDS).streams, Some(3), "an explicit cap is not overwritten");
    }

    #[test]
    fn buffering_respects_an_explicit_removal() {
        let removed = DecompressorLimits::new()
            .unbounded_output_len()
            .unbounded_streams()
            .for_buffered_output();

        assert_eq!(removed.resolve(ALL_BOUNDS).output_len, None, "opting out is the caller's decision");
        assert_eq!(removed.resolve(ALL_BOUNDS).streams, None, "opting out is the caller's decision");
        assert_eq!(
            DecompressorLimits::UNLIMITED.for_buffered_output().resolve(ALL_BOUNDS),
            FormatLimits::new(None, None, None),
            "UNLIMITED removes every bound, buffering or not"
        );
    }

    /// Stands in for a format's declared defaults.
    const DEFAULTS: FormatLimits = FormatLimits::new(Some(1_000), None, None);

    /// Stands in for defaults that set every bound.
    ///
    /// Real formats declare only a ratio, so resolving against [`DEFAULTS`] cannot tell "the caller
    /// removed this bound" from "there was nothing to remove". Tests about removal use this instead.
    const ALL_BOUNDS: FormatLimits = FormatLimits::new(Some(1_000), Some(4_096), Some(8));

    fn ratio(value: u32) -> NonZeroU32 {
        NonZeroU32::new(value).unwrap()
    }

    fn resolved(limits: DecompressorLimits) -> FormatLimits {
        limits.resolve(DEFAULTS)
    }

    #[test]
    fn default_overrides_nothing() {
        assert_eq!(DecompressorLimits::default(), DecompressorLimits::new());
        assert_eq!(resolved(DecompressorLimits::default()), DEFAULTS);
    }

    #[test]
    fn an_unset_bound_defers_to_the_format() {
        // The whole point of the override model: a caller who cares about one bound must not
        // silently clobber the other with a value calibrated for a different format.
        let limits = DecompressorLimits::new().max_output_len(NonZeroU64::new(4096).unwrap());
        let resolved = resolved(limits);

        assert_eq!(resolved.ratio, DEFAULTS.ratio, "the format's ratio must survive");
        assert_eq!(resolved.output_len, Some(4096));
    }

    #[test]
    fn unlimited_removes_the_formats_defaults() {
        let resolved = DecompressorLimits::UNLIMITED.resolve(ALL_BOUNDS);

        assert_eq!(resolved.ratio, None);
        assert_eq!(resolved.output_len, None);
        assert_eq!(resolved.streams, None);
        resolved.check(1, u64::MAX, u64::MAX).unwrap();
    }

    #[test]
    fn each_bound_can_be_removed_independently() {
        let no_ratio = DecompressorLimits::new().unbounded_ratio().resolve(ALL_BOUNDS);
        assert_eq!(no_ratio.ratio, None);
        assert_eq!(no_ratio.output_len, ALL_BOUNDS.output_len, "the others are untouched");
        assert_eq!(no_ratio.streams, ALL_BOUNDS.streams, "the others are untouched");

        let no_len = DecompressorLimits::new().unbounded_output_len().resolve(ALL_BOUNDS);
        assert_eq!(no_len.ratio, ALL_BOUNDS.ratio, "the others are untouched");
        assert_eq!(no_len.output_len, None);
        assert_eq!(no_len.streams, ALL_BOUNDS.streams, "the others are untouched");

        let no_streams = DecompressorLimits::new().unbounded_streams().resolve(ALL_BOUNDS);
        assert_eq!(no_streams.ratio, ALL_BOUNDS.ratio, "the others are untouched");
        assert_eq!(no_streams.output_len, ALL_BOUNDS.output_len, "the others are untouched");
        assert_eq!(no_streams.streams, None);
    }

    #[test]
    fn maximum_values_represent_unbounded_limits() {
        let maximums = DecompressorLimits::new()
            .max_ratio(NonZeroU32::MAX)
            .max_output_len(NonZeroU64::MAX)
            .max_streams(NonZeroU64::MAX);

        assert_eq!(maximums, DecompressorLimits::UNLIMITED);
        assert_eq!(maximums.resolve(ALL_BOUNDS), FormatLimits::new(None, None, None));
    }

    #[test]
    fn a_later_call_replaces_an_earlier_override() {
        let bounded = DecompressorLimits::new()
            .max_ratio(ratio(7))
            .max_output_len(NonZeroU64::new(99).unwrap())
            .max_streams(NonZeroU64::new(3).unwrap());
        let unlimited = bounded.unbounded_ratio().unbounded_output_len().unbounded_streams();

        assert_eq!(unlimited.resolve(ALL_BOUNDS), FormatLimits::new(None, None, None));

        let restored = unlimited
            .max_ratio(ratio(11))
            .max_output_len(NonZeroU64::new(42).unwrap())
            .max_streams(NonZeroU64::new(5).unwrap());

        assert_eq!(restored.resolve(ALL_BOUNDS), FormatLimits::new(Some(11), Some(42), Some(5)));
    }

    #[test]
    fn an_explicit_bound_overrides_the_format() {
        let resolved = resolved(DecompressorLimits::new().max_ratio(ratio(7)));

        assert_eq!(resolved.ratio, Some(7));
    }

    #[test]
    fn ratio_guard_rejects_a_bomb() {
        let error = DEFAULTS.check(1_000, 100 * 1024 * 1024, 1).unwrap_err();

        assert!(error.is_limit_exceeded());
    }

    #[test]
    fn ratio_guard_allows_multi_gigabyte_streams() {
        // An absolute cap rejects this case. A ratio guard must not reject it.
        DEFAULTS.check(64 * 1024 * 1024 * 1024, 640 * 1024 * 1024 * 1024, 1).unwrap();
    }

    #[test]
    fn ratio_guard_ignores_output_below_the_floor() {
        DEFAULTS.check(0, RATIO_FLOOR_BYTES, 1).unwrap();
    }

    #[test]
    fn the_ratio_floor_is_exactly_32_kib() {
        // Pinned as a literal (not `32 * 1024`) so a mutated multiplication in the constant's
        // definition cannot hide behind a test that recomputes the same expression.
        assert_eq!(RATIO_FLOOR_BYTES, 32_768);
    }

    #[test]
    fn ratio_guard_engages_immediately_above_the_floor() {
        let error = DEFAULTS.check(0, RATIO_FLOOR_BYTES + 1, 1).unwrap_err();

        assert!(error.is_limit_exceeded());
    }

    #[test]
    fn ratio_guard_allows_exactly_the_configured_ratio() {
        let limits = resolved(DecompressorLimits::new().max_ratio(ratio(2)));
        let input = RATIO_FLOOR_BYTES;

        limits.check(input, input * 2, 1).unwrap();
        let error = limits.check(input, input * 2 + 1, 1).unwrap_err();

        assert!(error.is_limit_exceeded());
    }

    #[test]
    fn absolute_bound_rejects_beyond_the_cap() {
        let limits = resolved(DecompressorLimits::new().max_output_len(NonZeroU64::new(100).unwrap()));
        let error = limits.check(1_000_000, 101, 1).unwrap_err();

        assert!(error.is_limit_exceeded());
    }

    #[test]
    fn absolute_bound_allows_exactly_the_cap() {
        let limits = resolved(DecompressorLimits::new().max_output_len(NonZeroU64::new(100).unwrap()));

        limits.check(1_000_000, 100, 1).unwrap();
    }

    #[test]
    fn ratio_multiplication_saturates_instead_of_overflowing() {
        let limits = resolved(DecompressorLimits::new().max_ratio(ratio(u32::MAX)));

        limits.check(u64::MAX, u64::MAX, 1).unwrap();
    }

    #[test]
    fn stream_count_is_bounded() {
        let limits = resolved(DecompressorLimits::new().max_streams(NonZeroU64::new(2).unwrap()));

        limits.check(100, 100, 2).unwrap();
        let error = limits.check(100, 100, 3).unwrap_err();

        assert!(error.is_limit_exceeded());
    }

    #[test]
    fn remaining_output_saturates_at_zero() {
        let limits = resolved(DecompressorLimits::new().max_output_len(NonZeroU64::new(100).unwrap()));

        assert_eq!(limits.remaining_output(40), Some(60));
        assert_eq!(limits.remaining_output(100), Some(0));
        assert_eq!(limits.remaining_output(101), Some(0));
        assert_eq!(DEFAULTS.remaining_output(100), None);
    }
}
