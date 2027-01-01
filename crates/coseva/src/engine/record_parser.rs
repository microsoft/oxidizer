// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Fast-path record parsers used by the engine.

#[cfg(test)]
use core::cell::Cell;
use core::cmp;
use core::ops::ControlFlow;

use coseva_unsafe::record;
#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
use coseva_unsafe::record::{PlainDecline, PlainMaskCache};
#[cfg(test)]
use coseva_unsafe::search;
use coseva_unsafe::storage::RecordStorage;

use super::append_owned_segment;
use crate::config::Limits;
use crate::search::{find2_near, find3_near};
#[cfg(any(
    test,
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
use crate::span::SpanStorage;
#[cfg(test)]
std::thread_local! {
    pub(super) static OWNED_QUOTED_KERNEL_CALLS: Cell<usize> = const {
        Cell::new(0)
    };
}

#[cfg(test)]
mod remediation_tests;

#[inline(always)]
#[expect(clippy::inline_always, reason = "the scalar-prefix adapter must not add a second call boundary")]
pub(super) fn try_parse_default_record<const CHECK_FIELD_LIMIT: bool>(input: &[u8], output: &mut RecordStorage) -> Option<usize> {
    record::try_parse_default_record::<CHECK_FIELD_LIMIT>(
        input,
        output,
        Limits::DEFAULT.max_record_bytes,
        Limits::DEFAULT.max_field_bytes,
        Limits::DEFAULT.max_fields,
    )
}

/// [`try_parse_default_record`] for a named dialect that differs from the
/// default one only in `DELIMITER`.
#[inline(always)]
#[expect(clippy::inline_always, reason = "the scalar-prefix adapter must not add a second call boundary")]
pub(super) fn try_parse_dialect_record<const DELIMITER: u8, const CHECK_FIELD_LIMIT: bool>(
    input: &[u8],
    output: &mut RecordStorage,
) -> Option<usize> {
    record::try_parse_record::<DELIMITER, CHECK_FIELD_LIMIT>(
        input,
        output,
        Limits::DEFAULT.max_record_bytes,
        Limits::DEFAULT.max_field_bytes,
        Limits::DEFAULT.max_fields,
    )
}

#[inline]
// #[gamma::skip(fn_value.bool_true, reason = "always checking field limits is equivalent: buffers no larger than the limit cannot contain an oversized raw field")]
fn window_needs_field_limit(input: &[u8]) -> bool {
    // #[gamma::skip(relational.gt_to_ge, reason = "checking at exact equality cannot reject a raw field, which is bounded by the entire input length")]
    input.len() > Limits::DEFAULT.max_field_bytes
}

pub(super) fn try_parse_default_record_windowed(input: &[u8], output: &mut RecordStorage) -> Option<usize> {
    // #[gamma::skip(cond.always_true, reason = "always using the checked kernel only adds impossible limit checks when the complete buffer fits the field limit")]
    if window_needs_field_limit(input) {
        try_parse_default_record::<true>(input, output)
    } else {
        try_parse_default_record::<false>(input, output)
    }
}

#[inline(always)]
#[expect(
    clippy::inline_always,
    reason = "maps the kernel's `(offset, finished)` tuple into `ControlFlow` without an extra call frame"
)]
fn quoted_outcome(parsed: Option<(usize, bool)>) -> Option<ControlFlow<usize, usize>> {
    let (offset, finished) = parsed?;
    Some(if finished {
        ControlFlow::Break(offset)
    } else {
        ControlFlow::Continue(offset)
    })
}

#[cfg(test)]
#[inline(never)]
fn try_parse_record_prefix<const DELIMITER: u8, const CHECK_FIELD_LIMIT: bool>(
    input: &[u8],
    output: &mut RecordStorage,
) -> Option<ControlFlow<usize, usize>> {
    try_parse_dialect_record::<DELIMITER, CHECK_FIELD_LIMIT>(input, output).map(ControlFlow::Break)
}

#[cfg(test)]
fn try_parse_default_quoted_record_structural_available() -> bool {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        crate::search::avx2_available()
    }
    #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
    {
        false
    }
}

#[cfg(target_arch = "x86_64")]
#[cfg(test)]
#[inline]
pub(super) fn default_plain_packed_available() -> bool {
    record::default_plain_packed_available()
}

#[cfg(target_arch = "x86_64")]
#[cfg(test)]
fn try_parse_default_plain_packed<const DELIMITER: u8>(input: &[u8], output: &mut RecordStorage) -> Option<usize> {
    record::try_parse_default_plain_packed::<DELIMITER>(input, output)
}

#[cfg(target_arch = "x86_64")]
#[inline]
pub(super) fn try_parse_default_plain_packed_cached<const DELIMITER: u8>(
    input: &[u8],
    record_start: usize,
    output: &mut RecordStorage,
    cache: &mut PlainMaskCache,
) -> Option<usize> {
    record::try_parse_default_plain_packed_cached::<DELIMITER, false>(input, record_start, output, cache)
}

#[cfg(target_arch = "x86_64")]
#[inline]
pub(super) fn try_parse_default_plain_packed_ascii_cached<const DELIMITER: u8>(
    input: &[u8],
    record_start: usize,
    output: &mut RecordStorage,
    cache: &mut PlainMaskCache,
) -> Option<usize> {
    record::try_parse_default_plain_packed_cached::<DELIMITER, true>(input, record_start, output, cache)
}

// gamma::skip(fn_value.ok, reason = "fabricating zero bytes consumed for the borrowed packed parser leaves its caller retrying the same record while accumulating output")
#[cfg(all(test, target_arch = "x86_64"))]
fn try_parse_default_borrowed_plain<const DELIMITER: u8>(
    input: &[u8],
    record_start: usize,
    spans: &mut SpanStorage,
) -> Result<usize, PlainDecline> {
    record::try_parse_default_borrowed_plain::<DELIMITER>(input, record_start, spans)
}

// gamma::skip(fn_value.ok, reason = "fabricating zero bytes consumed for the borrowed packed parser leaves its caller retrying the same record while accumulating output")
#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
#[inline]
pub(super) fn try_parse_default_borrowed_plain_cached<const DELIMITER: u8>(
    input: &[u8],
    record_start: usize,
    spans: &mut SpanStorage,
    cache: &mut PlainMaskCache,
) -> Result<usize, PlainDecline> {
    #[cfg(test)]
    CACHED_PLAIN_KERNEL_CALLS.with(|count| count.set(count.get() + 1));
    record::try_parse_default_borrowed_plain_cached::<DELIMITER>(input, record_start, spans, cache)
}

#[cfg(all(
    test,
    any(
        target_arch = "x86_64",
        all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
    )
))]
std::thread_local! {
    pub(super) static CACHED_PLAIN_KERNEL_CALLS: Cell<usize> = const { Cell::new(0) };
}

#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
#[inline(always)]
#[expect(
    clippy::inline_always,
    reason = "avoids an out-of-line push/pop + feature check wrapper on every borrowed quoted record"
)]
pub(super) fn try_parse_default_borrowed_quoted_window<const DELIMITER: u8>(
    input: &[u8],
    record_start: usize,
    spans: &mut SpanStorage,
    count_lines: bool,
) -> record::BorrowedQuotedOutcome {
    if count_lines {
        record::try_parse_borrowed_quoted_window::<DELIMITER, true>(input, record_start, spans)
    } else {
        record::try_parse_borrowed_quoted_window::<DELIMITER, false>(input, record_start, spans)
    }
}

#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
#[inline(always)]
#[expect(
    clippy::inline_always,
    reason = "avoids an out-of-line push/pop + feature check wrapper on every borrowed quoted record"
)]
pub(super) fn try_parse_default_borrowed_quoted<const DELIMITER: u8>(
    input: &[u8],
    record_start: usize,
    spans: &mut SpanStorage,
    count_lines: bool,
) -> Option<(usize, bool, u64)> {
    if count_lines {
        record::try_parse_borrowed_quoted_counting::<DELIMITER, true>(input, record_start, spans)
    } else {
        record::try_parse_borrowed_quoted_counting::<DELIMITER, false>(input, record_start, spans)
    }
}

#[cfg(target_arch = "x86_64")]
#[inline(always)]
#[expect(clippy::inline_always, reason = "avoids an out-of-line wrapper on every owned quoted record")]
pub(super) fn try_parse_default_owned_quoted_with_token<const DELIMITER: u8, const CERTIFY_ASCII: bool>(
    token: record::OwnedQuotedClmulToken,
    input: &[u8],
    record_start: usize,
    output: &mut RecordStorage,
    count_lines: bool,
) -> Option<(usize, record::OwnedQuoteState, u64)> {
    if count_lines {
        record::try_parse_default_owned_quoted_with_token::<DELIMITER, CERTIFY_ASCII, true>(token, input, record_start, output)
    } else {
        record::try_parse_default_owned_quoted_with_token::<DELIMITER, CERTIFY_ASCII, false>(token, input, record_start, output)
    }
}

#[cfg(target_arch = "x86_64")]
#[inline(always)]
#[expect(clippy::inline_always, reason = "avoids an out-of-line wrapper on every owned quoted record")]
fn try_parse_default_owned_quoted<const DELIMITER: u8, const CERTIFY_ASCII: bool>(
    input: &[u8],
    record_start: usize,
    output: &mut RecordStorage,
    count_lines: bool,
) -> Option<(usize, record::OwnedQuoteState, u64)> {
    let token = record::owned_quoted_clmul_token()?;
    try_parse_default_owned_quoted_with_token::<DELIMITER, CERTIFY_ASCII>(token, input, record_start, output, count_lines)
}

#[cfg(any(
    test,
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
pub(super) fn try_parse_default_borrowed_record(
    input: &[u8],
    record_start: usize,
    spans: &mut SpanStorage,
    limits: Limits,
) -> record::BorrowedQuoted {
    let remaining = input.len().saturating_sub(record_start);
    // #[gamma::skip(cond.always_false, relational.le_to_lt, reason = "tightening these sufficient window bounds or declining the shortcut uses the same parser with redundant limit checks")]
    if remaining <= limits.max_record_bytes && remaining <= limits.max_field_bytes && remaining < limits.max_fields {
        return record::try_parse_default_borrowed_record_bounded(input, record_start, spans);
    }
    record::try_parse_default_borrowed_record(
        input,
        record_start,
        spans,
        limits.max_record_bytes,
        limits.max_field_bytes,
        limits.max_fields,
    )
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[inline]
fn structural_input_limit(input: &[u8]) -> usize {
    input.len()
}

// gamma::skip(fn_value.some, reason = "fabricating a zero-length structural parse reports success without consuming input, so streaming callers repeatedly enqueue the same record")
#[inline(never)]
#[cfg(test)]
fn try_parse_default_quoted_record_structural<const CHECK_FIELD_LIMIT: bool>(
    input: &[u8],
    output: &mut RecordStorage,
) -> Option<ControlFlow<usize, usize>> {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        if let Some(parsed) = quoted_outcome(record::try_parse_default_quoted_record_structural::<CHECK_FIELD_LIMIT>(
            input,
            output,
            structural_input_limit(input),
        )) {
            return Some(parsed);
        }
    }
    output.clear_fields();
    try_parse_record_prefix::<b',', CHECK_FIELD_LIMIT>(input, output)
}

#[cfg(test)]
fn try_parse_quoted_record_structural_appending<const DELIMITER: u8, const CHECK_FIELD_LIMIT: bool>(
    input: &[u8],
    output: &mut RecordStorage,
) -> Option<ControlFlow<usize, usize>> {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        let initial_fields = output.len();
        let initial_bytes = output.bytes_len();
        match quoted_outcome(
            record::try_parse_quoted_record_structural_appending::<DELIMITER, CHECK_FIELD_LIMIT>(
                input,
                output,
                structural_input_limit(input),
            ),
        ) {
            Some(parsed) => return Some(parsed),
            None => output.truncate_storage(initial_fields, initial_bytes),
        }
    }
    try_parse_record_prefix::<DELIMITER, CHECK_FIELD_LIMIT>(input, output)
}

pub(super) fn try_parse_default_quoted_record_structural_windowed(
    input: &[u8],
    output: &mut RecordStorage,
) -> Option<ControlFlow<usize, usize>> {
    // #[gamma::skip(cond.always_true, reason = "always using the checked kernel only adds impossible limit checks when the complete buffer fits the field limit")]
    if window_needs_field_limit(input) {
        try_parse_windowed_quoted::<true>(input, output)
    } else {
        try_parse_windowed_quoted::<false>(input, output)
    }
}

fn try_parse_windowed_quoted<const CHECK_FIELD_LIMIT: bool>(input: &[u8], output: &mut RecordStorage) -> Option<ControlFlow<usize, usize>> {
    try_parse_default_quoted_record::<CHECK_FIELD_LIMIT>(input, output)
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
pub(super) fn try_parse_interior_record_structural_ascii<const DELIMITER: u8>(
    input: &[u8],
    output: &mut RecordStorage,
) -> Option<ControlFlow<usize, usize>> {
    quoted_outcome(if window_needs_field_limit(input) {
        record::try_parse_quoted_record_structural_ascii::<DELIMITER, true>(input, output, structural_input_limit(input))
    } else {
        record::try_parse_quoted_record_structural_ascii::<DELIMITER, false>(input, output, structural_input_limit(input))
    })
}

// #[gamma::skip(fn_value.some, reason = "fabricating a zero-length quoted-prefix parse reports a completed or resumable prefix without consuming input, so owned callers retry the same record until timeout")]
/// Parse the leading quoted fields of a record, stopping at the first field
/// that is not quoted.
///
/// The scalar parser locates each closing quote with one search per quoted
/// field and stops at the first unquoted column so the vectorized kernel can
/// scan the remaining plain tail together. In the quoted-prefix benchmark
/// (`benches/quoted.rs`), scalar per-field unquoted scanning cost ~46 more
/// instructions per field than handing the plain tail to the kernel.
///
/// Returns `ControlFlow::Break(consumed)` when the record finishes, or
/// `ControlFlow::Continue(offset)` at the first unquoted field.
#[cfg(test)]
#[inline(always)]
#[expect(
    clippy::inline_always,
    reason = "owned quoted records enter this adapter once per record; specializing its fixed limits in the caller removes a hot wrapper frame"
)]
fn try_parse_default_quoted_prefix<const CHECK_FIELD_LIMIT: bool>(
    input: &[u8],
    output: &mut RecordStorage,
) -> Option<ControlFlow<usize, usize>> {
    quoted_outcome(record::try_parse_default_quoted_prefix::<CHECK_FIELD_LIMIT>(
        input,
        output,
        Limits::DEFAULT.max_record_bytes,
        Limits::DEFAULT.max_field_bytes,
        Limits::DEFAULT.max_fields,
    ))
}

/// Parse one default-dialect quoted/mixed record, using SIMD acceleration when
/// the target and input support it and falling back to portable parsing
/// otherwise.
#[inline(always)]
#[expect(
    clippy::inline_always,
    reason = "owned quoted records enter this adapter once per record; specializing its fixed limits in the caller removes a hot wrapper frame"
)]
pub(super) fn try_parse_default_quoted_record<const CHECK_FIELD_LIMIT: bool>(
    input: &[u8],
    output: &mut RecordStorage,
) -> Option<ControlFlow<usize, usize>> {
    #[cfg(target_arch = "x86_64")]
    if let Some((consumed, _, _)) = try_parse_default_owned_quoted::<b',', false>(input, 0, output, false) {
        return Some(ControlFlow::Break(consumed));
    }
    #[cfg(test)]
    OWNED_QUOTED_KERNEL_CALLS.set(OWNED_QUOTED_KERNEL_CALLS.get() + 1);
    quoted_outcome(record::try_parse_default_quoted_record::<CHECK_FIELD_LIMIT>(
        input,
        output,
        Limits::DEFAULT.max_record_bytes,
        Limits::DEFAULT.max_field_bytes,
        Limits::DEFAULT.max_fields,
    ))
}

/// Like [`try_parse_default_quoted_record`], with a custom delimiter.
#[inline(always)]
#[expect(
    clippy::inline_always,
    reason = "owned quoted records enter this adapter once per record; specializing its fixed limits in the caller removes a hot wrapper frame"
)]
pub(super) fn try_parse_dialect_quoted_record<const DELIMITER: u8, const CHECK_FIELD_LIMIT: bool>(
    input: &[u8],
    output: &mut RecordStorage,
) -> Option<ControlFlow<usize, usize>> {
    #[cfg(target_arch = "x86_64")]
    if let Some((consumed, _, _)) = try_parse_default_owned_quoted::<DELIMITER, false>(input, 0, output, false) {
        return Some(ControlFlow::Break(consumed));
    }
    quoted_outcome(record::try_parse_quoted_record::<DELIMITER, CHECK_FIELD_LIMIT>(
        input,
        output,
        Limits::DEFAULT.max_record_bytes,
        Limits::DEFAULT.max_field_bytes,
        Limits::DEFAULT.max_fields,
    ))
}

/// Function-pointer adapter for [`try_parse_named_dialect_record_runtime`].
///
/// Kept out of line because callers only invoke it indirectly through
/// `Engine::owned_parser` for backslash-escaped CSV and TSV, avoiding
/// redundant copies of the runtime loop across instantiations.
#[inline(never)]
pub(super) fn try_parse_named_dialect_record<const DELIMITER: u8, const CHECK_FIELD_LIMIT: bool>(
    input: &[u8],
    output: &mut RecordStorage,
) -> Option<usize> {
    try_parse_named_dialect_record_runtime(input, output, DELIMITER, CHECK_FIELD_LIMIT)
}

/// Parse one record for a named backslash-escaped dialect (`BACKSLASH_CSV` or
/// `BACKSLASH_TSV`).
fn try_parse_named_dialect_record_runtime(
    input: &[u8],
    output: &mut RecordStorage,
    delimiter: u8,
    check_field_limit: bool,
) -> Option<usize> {
    let scan_end = cmp::min(input.len(), Limits::DEFAULT.max_record_bytes);
    let input = &input[..scan_end];
    let mut location = 0;
    loop {
        let &first = input.get(location)?;
        if output.len() == Limits::DEFAULT.max_fields {
            return None;
        }
        if first == b'"' {
            let mut field_raw_bytes = 0;
            let mut segment_start = location + 1;
            let mut cursor = segment_start;
            loop {
                // `location` names the first byte obtained above, so
                // `cursor <= input.len()` and search offsets remain in the suffix.
                let remaining = &input[cursor..];
                let relative = find2_near(b'"', b'\\', remaining)?;
                let at = cursor + relative;
                let segment = &input[segment_start..at];
                if check_field_limit && segment.len() > Limits::DEFAULT.max_field_bytes - field_raw_bytes {
                    return None;
                }
                append_owned_segment(output, segment);
                // #[gamma::skip(cond.always_true, reason = "this counter is read only when field checks are enabled; unconditional accounting is bounded by the scanned input length")]
                if check_field_limit {
                    field_raw_bytes += segment.len();
                }
                let byte = input[at];
                if byte == b'\\' {
                    let &escaped = input.get(at + 1)?;
                    if escaped != b'"' && escaped != b'\\' {
                        return None;
                    }
                    // #[gamma::skip(logical.and_remove_left, tag = "equivalent", reason = "when field checks are disabled every update of field_raw_bytes is also disabled, so the counter remains zero")]
                    if check_field_limit && field_raw_bytes > Limits::DEFAULT.max_field_bytes - 2 {
                        return None;
                    }
                    // #[gamma::skip(cond.always_true, reason = "this counter is read only when field checks are enabled; each update accounts for a distinct consumed escape")]
                    if check_field_limit {
                        field_raw_bytes += 2;
                    }
                    output.push_byte(escaped);
                    // gamma::skip(stmt.delete_assign, reason = "not advancing past a backslash escape makes the inner quote search rediscover the same escape forever")
                    // gamma::skip(literal.int_to_zero, reason = "a zero escape width leaves the quoted-field cursor on the same escape forever")
                    cursor = at + 2;
                    // gamma::skip(stmt.delete_assign, reason = "leaving the next segment at the old offset repeatedly appends the already-consumed escape prefix and grows output without bound")
                    // gamma::skip(assign_value.default, reason = "resetting the segment start to zero repeatedly appends the record prefix after every escape and exhausts memory")
                    segment_start = cursor;
                    // gamma::skip(loop.continue_to_break, reason = "breaking after an escape leaves the outer record loop on the opening quote because `location` has not advanced")
                    continue;
                }
                output.finish_field();
                let after_quote = at + 1;
                match input.get(after_quote) {
                    Some(&byte) if byte == delimiter => {
                        // gamma::skip(stmt.delete_assign, reason = "not advancing past the delimiter makes the outer record loop parse the delimiter as the next field forever")
                        // gamma::skip(assign_value.default, reason = "resetting location after a quoted field restarts the record and repeatedly appends its first field")
                        location = after_quote + 1;
                        // gamma::skip(loop.break_to_continue, reason = "continuing the inner quoted-field loop after its closing quote repeatedly searches from the settled field")
                        // gamma::skip(loop.delete_break, reason = "deleting the inner-loop exit after a closing quote leaves the parser in an unbounded quote scan")
                        break;
                    }
                    Some(b'\n') => return Some(after_quote + 1),
                    Some(b'\r') if input.get(after_quote + 1) == Some(&b'\n') => {
                        return Some(after_quote + 2);
                    }
                    _ => return None,
                }
            }
        } else {
            let remaining = &input[location..];
            let relative = find3_near(delimiter, b'"', b'\n', remaining)?;
            let at = location + relative;
            let byte = input[at];
            if byte == b'"' {
                return None;
            }
            let field_end = if byte == b'\n' && at > location && input[at - 1] == b'\r' {
                at - 1
            } else {
                at
            };
            let segment = &input[location..field_end];
            if check_field_limit && segment.len() > Limits::DEFAULT.max_field_bytes {
                return None;
            }
            append_owned_segment(output, segment);
            output.finish_field();
            location = at + 1;
            if byte == b'\n' {
                return Some(location);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use core::iter::repeat_n;

    use coseva_unsafe::storage::RecordStorage as ByteRecord;

    use super::*;
    use crate::span::Span;

    fn filler(byte: u8, len: usize) -> Vec<u8> {
        repeat_n(byte, len).collect()
    }

    fn avx_window(record: &[u8]) -> Vec<u8> {
        let mut input = record.to_vec();
        while input.len() < 64 {
            input.extend_from_slice(b"x,y\n");
        }
        input
    }

    fn packed_window(record: &[u8]) -> Vec<u8> {
        let mut input = record.to_vec();
        let required = record.len().div_ceil(32) * 32;
        input.resize(required, b'x');
        input
    }

    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    #[test]
    fn interior_ascii_parser_limits_the_record_not_the_remaining_window() {
        if !try_parse_default_quoted_record_structural_available() {
            return;
        }
        for len in [Limits::DEFAULT.max_field_bytes, Limits::DEFAULT.max_field_bytes + 1] {
            let mut input = b"a,\"b\"\n".to_vec();
            input.resize(len, b'x');
            let mut output = ByteRecord::new();
            assert_eq!(
                try_parse_interior_record_structural_ascii::<b','>(&input, &mut output),
                Some(ControlFlow::Break(6))
            );
            assert_eq!(output.iter().collect::<Vec<_>>(), [b"a", b"b"]);
        }
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "native tests check production-sized default limits; compact parser and streaming-limit tests are the manual Miri targets"
    )]
    fn default_record_bails_when_a_quoted_field_exceeds_the_byte_limit() {
        let max_field = Limits::DEFAULT.max_field_bytes;
        let mut input = Vec::with_capacity(max_field + 4);
        input.push(b'"');
        input.extend(filler(b'x', max_field + 1));
        input.extend_from_slice(b"\"\n");
        let mut output = ByteRecord::new();
        let result = try_parse_default_record::<true>(&input, &mut output);
        assert!(result.is_none(), "an over-long quoted field must bail");
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "native tests check production-sized default limits; compact parser and streaming-limit tests are the manual Miri targets"
    )]
    fn default_record_bails_when_an_unquoted_field_exceeds_the_byte_limit() {
        // A trailing delimiter and newline terminate the record so the
        // byte-limit check is reached rather than bailing for lack of a
        // terminator.
        let max_field = Limits::DEFAULT.max_field_bytes;
        let mut input = filler(b'x', max_field + 1);
        input.extend_from_slice(b",z\n");
        let mut output = ByteRecord::new();
        let result = try_parse_default_record::<true>(&input, &mut output);
        assert!(result.is_none(), "an over-long unquoted field must bail");
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "native tests check production-sized default limits; compact parser and streaming-limit tests are the manual Miri targets"
    )]
    fn default_record_accepts_a_field_exactly_at_the_byte_limit() {
        let max_field = Limits::DEFAULT.max_field_bytes;
        let mut input = filler(b'x', max_field);
        input.push(b'\n');
        let mut output = ByteRecord::new();

        assert_eq!(try_parse_default_record::<true>(&input, &mut output), Some(input.len()));
        assert_eq!(output.len(), 1);
        assert_eq!(output.get(0).map(<[u8]>::len), Some(max_field));
    }

    #[test]
    fn borrowed_record_uses_the_exact_supplied_field_limit() {
        let exact = b"a\n";
        let mut exact_spans = SpanStorage::with_capacity(1);
        assert!(exact_spans.begin(exact, Span::MAX_OFFSET));
        assert_eq!(
            try_parse_default_borrowed_record(exact, 0, &mut exact_spans, Limits::new(16, 1, 2),),
            record::BorrowedQuoted::Parsed {
                consumed: exact.len(),
                terminated: true,
            }
        );

        let over = b"ab\n";
        let mut over_spans = SpanStorage::with_capacity(1);
        assert!(over_spans.begin(over, Span::MAX_OFFSET));
        assert_ne!(
            try_parse_default_borrowed_record(over, 0, &mut over_spans, Limits::new(16, 1, 2),),
            record::BorrowedQuoted::Parsed {
                consumed: over.len(),
                terminated: true,
            }
        );
    }

    #[test]
    fn structural_fallback_clears_stale_output_before_scalar_parse() {
        let field = filler(b'x', 80);
        let mut input = Vec::from(&b"\""[..]);
        input.extend_from_slice(&field);
        input.extend_from_slice(b"\"\n");
        let mut output = ByteRecord::new();
        output.append_field(b"stale");

        assert_eq!(
            try_parse_default_quoted_record_structural::<true>(&input, &mut output),
            Some(ControlFlow::Break(input.len()))
        );
        assert_eq!(output.len(), 1);
        assert_eq!(output.get(0), Some(field.as_slice()));
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "native tests check production-sized default limits; compact parser and streaming-limit tests are the manual Miri targets"
    )]
    fn named_dialect_record_rejects_oversized_extra_field_without_growing_byte_capacity() {
        for quoted in [false, true] {
            let mut input = Vec::with_capacity(Limits::DEFAULT.max_fields + 8_200);
            input.extend_from_slice(b"\"a\"");
            input.resize(input.len() + Limits::DEFAULT.max_fields, b',');
            if quoted {
                input.push(b'"');
            }
            input.resize(input.len() + 8_192, b'x');
            if quoted {
                input.push(b'"');
            }
            input.push(b'\n');

            let mut output = RecordStorage::with_capacity(Limits::DEFAULT.max_fields, 64);
            let initial_cap = output.byte_capacity();
            assert!(try_parse_named_dialect_record::<b',', false>(&input, &mut output).is_none());
            assert_eq!(output.byte_capacity(), initial_cap);
            assert_eq!(output.bytes_len(), 1);
            assert_eq!(output.len(), Limits::DEFAULT.max_fields);
        }
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "native tests check production-sized default limits; compact parser and streaming-limit tests are the manual Miri targets"
    )]
    fn default_record_bails_when_a_quoted_last_field_exceeds_the_field_count_limit() {
        let mut input = filler(b',', Limits::DEFAULT.max_fields);
        input.extend_from_slice(b"\"z\"\n");
        let mut output = ByteRecord::new();
        let result = try_parse_default_record::<false>(&input, &mut output);
        assert!(result.is_none(), "a quoted field past the field-count limit must bail");
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "native tests check production-sized default limits; compact parser and streaming-limit tests are the manual Miri targets"
    )]
    fn default_record_bails_when_an_unquoted_last_field_exceeds_the_field_count_limit() {
        // The trailing newline lets the field actually terminate, so the
        // field-count check inside `finish_default_field` is reached instead
        // of the kernel bailing earlier for lack of a delimiter.
        let mut input = filler(b',', Limits::DEFAULT.max_fields);
        input.extend_from_slice(b"z\n");
        let mut output = ByteRecord::new();
        let result = try_parse_default_record::<false>(&input, &mut output);
        assert!(result.is_none(), "an unquoted field past the field-count limit must bail");
    }

    // ── try_parse_default_plain_packed ──────────────────────────────────────

    #[cfg(target_arch = "x86_64")]
    #[test]
    #[cfg_attr(
        miri,
        ignore = "native CPU capability check; Miri emulates CPU features, while parser ownership paths retain direct Miri tests"
    )]
    fn x86_64_ci_exercises_the_packed_plain_kernel() {
        // Availability is decided differently in the two configurations, so
        // this asserts what each one can actually promise. With `std` it is
        // run-time detection: hosts without AVX2/BMI2 skip the hardware
        // assertion unless `COSEVA_REQUIRE_AVX2_BMI2` is set (for CI hosts
        // expected to exercise the packed kernel). Without `std` there is no
        // run-time detection: `coseva_unsafe` falls back to
        // `cfg!(target_feature = ...)`, so the kernel is available exactly
        // when built with AVX2 and BMI2.
        #[cfg(any(test, feature = "std"))]
        {
            if cfg!(all(target_feature = "avx2", target_feature = "bmi2")) {
                assert!(default_plain_packed_available());
            }
            if std::env::var_os("COSEVA_REQUIRE_AVX2_BMI2").is_some() {
                assert!(
                    default_plain_packed_available(),
                    "COSEVA_REQUIRE_AVX2_BMI2 is set, so this x86_64 host must expose AVX2 and BMI2"
                );
            }
        }
        #[cfg(not(any(test, feature = "std")))]
        assert_eq!(
            default_plain_packed_available(),
            cfg!(all(target_feature = "avx2", target_feature = "bmi2")),
            "without `std` the packed kernel is gated on compile-time target features, \
             not on what the host turns out to support"
        );
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn packed_plain_record_decodes_fields_across_blocks() {
        if !default_plain_packed_available() {
            return;
        }
        let record = b"abcdefghijklmnopqrst,,uvwxyz0123456789,c\r\n";
        let input = packed_window(record);
        let mut output = ByteRecord::new();
        let consumed = try_parse_default_plain_packed::<b','>(&input, &mut output).expect("the packed parser should finish the record");
        assert_eq!(consumed, record.len());
        assert_eq!(
            output.iter().collect::<Vec<_>>(),
            [
                b"abcdefghijklmnopqrst".as_slice(),
                b"".as_slice(),
                b"uvwxyz0123456789".as_slice(),
                b"c".as_slice(),
            ]
        );
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn packed_plain_record_handles_every_block_edge() {
        if !default_plain_packed_available() {
            return;
        }
        for newline in [0, 31, 32, 63, 64, 95] {
            let mut record = filler(b'x', newline);
            record.push(b'\n');
            let input = packed_window(&record);
            let mut output = ByteRecord::new();
            let consumed =
                try_parse_default_plain_packed::<b','>(&input, &mut output).expect("the packed parser should find the boundary newline");
            assert_eq!(consumed, record.len());
            assert_eq!(output.get(0), Some(&record[..newline]));
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn packed_plain_record_clears_partial_output_before_quote_fallback() {
        if !default_plain_packed_available() {
            return;
        }
        let mut record = filler(b'x', 40);
        record.extend_from_slice(b"\"bad\"\n");
        let input = packed_window(&record);
        let mut output = ByteRecord::new();
        assert!(try_parse_default_plain_packed::<b','>(&input, &mut output).is_none());
        assert!(output.is_empty());
        assert_eq!(output.as_slice(), &[] as &[u8]);
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn packed_plain_record_clears_partial_output_before_short_tail_fallback() {
        if !default_plain_packed_available() {
            return;
        }
        let input = filler(b'x', 40);
        let mut output = ByteRecord::new();
        assert!(try_parse_default_plain_packed::<b','>(&input, &mut output).is_none());
        assert!(output.is_empty());
        assert_eq!(output.as_slice(), &[] as &[u8]);
    }

    // ── try_parse_default_borrowed_plain ───────────────────────────────────

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn batched_borrowed_plain_record_decodes_fields_across_blocks() {
        if !crate::search::avx2_available() {
            return;
        }
        let prefix = b"skip:";
        let record = b"abcdefghijklmnopqrst,,uvwxyz0123456789,c\r\n";
        let mut input = prefix.to_vec();
        input.extend_from_slice(record);
        input.resize(prefix.len() + record.len().div_ceil(32) * 32, b'x');
        let mut spans = SpanStorage::with_capacity(8);
        assert!(spans.begin(&input, Span::MAX_OFFSET));
        let consumed = try_parse_default_borrowed_plain::<b','>(&input, prefix.len(), &mut spans)
            .expect("the batched parser should finish the record");
        assert_eq!(consumed, record.len());
        let spans = spans.resolved(&input);
        assert_eq!(
            spans
                .span_iter()
                .enumerate()
                .map(|(index, _)| spans.get(index).expect("span resolves"))
                .collect::<Vec<_>>(),
            [
                b"abcdefghijklmnopqrst".as_slice(),
                b"".as_slice(),
                b"uvwxyz0123456789".as_slice(),
                b"c".as_slice(),
            ]
        );
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn batched_borrowed_plain_record_handles_every_block_edge() {
        if !crate::search::avx2_available() {
            return;
        }
        for newline in [0, 31, 32, 63, 64, 95] {
            let mut record = filler(b'x', newline);
            record.push(b'\n');
            let input = packed_window(&record);
            let mut spans = SpanStorage::with_capacity(1);
            assert!(spans.begin(&input, Span::MAX_OFFSET));
            let consumed = try_parse_default_borrowed_plain::<b','>(&input, 0, &mut spans)
                .expect("the batched parser should find the boundary newline");
            assert_eq!(consumed, record.len());
            let spans = spans.resolved(&input);
            assert_eq!(spans.len(), 1);
            assert_eq!(spans.get(0), Some(&record[..newline]));
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn batched_borrowed_plain_record_restores_spans_before_fallback() {
        if !crate::search::avx2_available() {
            return;
        }
        let mut record = filler(b'x', 40);
        record.extend_from_slice(b",\"bad\"\n");
        let input = packed_window(&record);
        let mut spans = SpanStorage::with_capacity(8);
        assert!(spans.begin(&input, Span::MAX_OFFSET));
        assert!(spans.try_push_input_bounded(0..1, false, 8, 8));
        assert_eq!(
            try_parse_default_borrowed_plain::<b','>(&input, 0, &mut spans),
            Err(PlainDecline::Quote)
        );
        let spans = spans.resolved(&input);
        assert_eq!(spans.len(), 1);
        assert_eq!(spans.get(0), Some(b"x".as_slice()));
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn batched_borrowed_plain_record_restores_spans_before_short_tail_fallback() {
        if !crate::search::avx2_available() {
            return;
        }
        let input = filler(b'x', 40);
        let mut spans = SpanStorage::with_capacity(8);
        assert!(spans.begin(&input, Span::MAX_OFFSET));
        assert!(spans.try_push_input_bounded(0..1, false, 8, 8));
        assert_eq!(
            try_parse_default_borrowed_plain::<b','>(&input, 0, &mut spans),
            Err(PlainDecline::Other)
        );
        assert_eq!(spans.len(), 1);
    }

    #[test]
    fn specialized_borrowed_quoted_record_returns_borrowed_fields() {
        let prefix = b"skip:";
        let record = b"\"alpha\",\"b,c\",3\r\n";
        let mut input = prefix.to_vec();
        input.extend_from_slice(record);
        input.resize(64 + prefix.len(), b'x');
        let mut spans = SpanStorage::with_capacity(8);
        assert!(spans.begin(&input, Span::MAX_OFFSET));
        let result = try_parse_default_borrowed_record(&input, prefix.len(), &mut spans, Limits::DEFAULT);
        assert_eq!(
            result,
            record::BorrowedQuoted::Parsed {
                consumed: record.len(),
                terminated: true,
            }
        );
        let spans = spans.resolved(&input);
        assert_eq!(
            spans
                .span_iter()
                .enumerate()
                .map(|(index, _)| spans.get(index).expect("span resolves"))
                .collect::<Vec<_>>(),
            [b"alpha".as_slice(), b"b,c".as_slice(), b"3".as_slice()]
        );
    }

    #[test]
    fn specialized_borrowed_quoted_record_unescapes_into_scratch() {
        let record = b"\"a\"\"b\",c\n";
        let input = packed_window(record);
        let mut spans = SpanStorage::with_capacity(8);
        assert!(spans.begin(&input, Span::MAX_OFFSET));
        assert!(spans.try_push_input_bounded(0..1, false, 8, 8));
        let result = try_parse_default_borrowed_record(&input, 0, &mut spans, Limits::DEFAULT);
        assert_eq!(
            result,
            record::BorrowedQuoted::Parsed {
                consumed: record.len(),
                terminated: true,
            }
        );
        assert_eq!(spans.resolved(&input).get(1), Some(b"a\"b".as_slice()));
    }

    #[test]
    fn specialized_borrowed_record_rejects_input_larger_than_storage_bound() {
        let mut spans = SpanStorage::with_capacity(2);
        assert!(spans.begin(b"a", Span::MAX_OFFSET));
        assert_eq!(
            try_parse_default_borrowed_record(b"a,b\n", 0, &mut spans, Limits::DEFAULT),
            record::BorrowedQuoted::Unsupported
        );
        assert!(spans.resolved(b"a").is_empty());
    }

    // ── try_parse_default_quoted_record_structural ───────────────────────────

    #[test]
    fn structural_parser_stops_at_the_end_of_its_input_window() {
        let full = b"\"a\",b\n\"next\",c\n";
        let mut output = ByteRecord::new();
        assert_eq!(
            try_parse_default_quoted_record_structural::<true>(&full[..6], &mut output),
            Some(ControlFlow::Break(6))
        );
        assert_eq!(output.iter().collect::<Vec<_>>(), [b"a".as_slice(), b"b"]);

        output.clear();
        assert!(try_parse_default_quoted_record_structural::<true>(&full[..5], &mut output).is_none());
    }

    #[test]
    fn quoted_structural_record_decodes_separated_quotes_and_embedded_structurals() {
        if !try_parse_default_quoted_record_structural_available() {
            return;
        }
        let record = b"id,\"a,b\",7,\"x\ny\",\"z\"\r\n";
        let input = avx_window(record);
        let mut output = ByteRecord::new();
        let parsed = try_parse_default_quoted_record_structural::<true>(&input, &mut output)
            .expect("the quote-aware structural path should parse the record");
        assert_eq!(parsed, ControlFlow::Break(record.len()));
        assert_eq!(
            output.iter().collect::<Vec<_>>(),
            [
                b"id".as_slice(),
                b"a,b".as_slice(),
                b"7".as_slice(),
                b"x\ny".as_slice(),
                b"z".as_slice(),
            ]
        );
    }

    #[test]
    fn quoted_structural_record_decodes_doubled_quotes_from_the_mask() {
        if !try_parse_default_quoted_record_structural_available() {
            return;
        }
        let record = b"id,\"a\"\"b\",7,\"x\",\"y\"\n";
        let input = avx_window(record);
        let mut output = ByteRecord::new();
        let parsed = try_parse_default_quoted_record_structural::<true>(&input, &mut output)
            .expect("the scalar fallback should decode doubled quotes");
        assert_eq!(parsed, ControlFlow::Break(record.len()));
        assert_eq!(output.get(1), Some(&b"a\"b"[..]));
    }

    #[test]
    fn quoted_structural_record_decodes_leading_escaped_fields() {
        if !try_parse_default_quoted_record_structural_available() {
            return;
        }
        let record = b"\"Bo\"\"ton\",\"Ma\"\"sachusetts\",4500000,42.3601,-71.0589,true\n";
        let input = avx_window(record);
        let mut output = ByteRecord::new();
        let parsed = try_parse_default_quoted_record_structural::<true>(&input, &mut output)
            .expect("the structural parser should decode the escaped record");
        assert_eq!(parsed, ControlFlow::Break(record.len()));
        assert_eq!(
            output.iter().collect::<Vec<_>>(),
            [
                b"Bo\"ton".as_slice(),
                b"Ma\"sachusetts".as_slice(),
                b"4500000".as_slice(),
                b"42.3601".as_slice(),
                b"-71.0589".as_slice(),
                b"true".as_slice(),
            ]
        );
    }

    #[test]
    fn quoted_structural_fallback_preserves_existing_prefix() {
        let mut output = ByteRecord::new();
        output.append_field(b"Boston");
        let parsed = try_parse_quoted_record_structural_appending::<b',', true>(b"\"Massachusetts\",1\n", &mut output)
            .expect("the scalar fallback should complete a short quoted tail");
        assert_eq!(parsed, ControlFlow::Break(18));
        assert_eq!(
            output.iter().collect::<Vec<_>>(),
            [b"Boston".as_slice(), b"Massachusetts".as_slice(), b"1".as_slice()]
        );
    }

    #[test]
    fn quoted_structural_record_decodes_doubled_quotes_across_the_mask_boundary() {
        if !try_parse_default_quoted_record_structural_available() {
            return;
        }
        let mut record = b"a,\"".to_vec();
        record.extend(filler(b'x', 28));
        record.extend_from_slice(b"\"\"y\",b\n");
        assert_eq!(&record[31..33], b"\"\"");
        let input = avx_window(&record);
        let mut output = ByteRecord::new();
        let parsed = try_parse_default_quoted_record_structural::<true>(&input, &mut output)
            .expect("the doubled quote crossing the mask boundary should decode");
        assert_eq!(parsed, ControlFlow::Break(record.len()));
        let mut expected = filler(b'x', 28);
        expected.extend_from_slice(b"\"y");
        assert_eq!(output.get(1), Some(expected.as_slice()));
    }

    #[test]
    fn quoted_structural_record_decodes_a_doubled_quote_next_to_the_closing_quote() {
        if !try_parse_default_quoted_record_structural_available() {
            return;
        }
        let record = b"a,\"x\"\"\",b\n";
        let input = avx_window(record);
        let mut output = ByteRecord::new();
        let parsed = try_parse_default_quoted_record_structural::<true>(&input, &mut output)
            .expect("an escaped quote immediately before the closing quote should decode");
        assert_eq!(parsed, ControlFlow::Break(record.len()));
        assert_eq!(output.get(1), Some(&b"x\""[..]));
    }

    #[test]
    fn quoted_structural_record_handles_each_mask_boundary() {
        if !try_parse_default_quoted_record_structural_available() {
            return;
        }
        for newline in [31, 32, 63] {
            let field = filler(b'x', newline - 6);
            let mut record = b"a,\"".to_vec();
            record.extend_from_slice(&field);
            record.extend_from_slice(b"\",b\n");
            assert_eq!(record.len() - 1, newline);
            let input = avx_window(&record);

            // Call the structural kernel directly so a silent scalar fallback
            // cannot mask a boundary regression.
            #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
            {
                let mut direct = ByteRecord::new();
                let direct_parsed = quoted_outcome(record::try_parse_default_quoted_record_structural::<true>(
                    &input,
                    &mut direct,
                    structural_input_limit(&input),
                ));
                assert_eq!(
                    direct_parsed,
                    Some(ControlFlow::Break(record.len())),
                    "structural kernel must handle mask boundary at newline={newline} without falling back"
                );
                assert_eq!(direct.get(1), Some(field.as_slice()));
            }

            let mut output = ByteRecord::new();
            let parsed =
                try_parse_default_quoted_record_structural::<true>(&input, &mut output).expect("the record should cross the mask boundary");
            assert_eq!(parsed, ControlFlow::Break(record.len()));
            assert_eq!(output.get(1), Some(field.as_slice()));
        }

        // A record whose newline falls at byte 64 is past the two 32-byte
        // blocks: the structural kernel declines it, and the wrapper falls back.
        let field = filler(b'x', 64 - 6);
        let mut past_two_blocks = b"a,\"".to_vec();
        past_two_blocks.extend_from_slice(&field);
        past_two_blocks.extend_from_slice(b"\",b\n");
        assert_eq!(past_two_blocks.len() - 1, 64);
        let input = avx_window(&past_two_blocks);
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        {
            let mut declined = ByteRecord::new();
            let direct_parsed = quoted_outcome(record::try_parse_default_quoted_record_structural::<true>(
                &input,
                &mut declined,
                structural_input_limit(&input),
            ));
            assert_eq!(
                direct_parsed, None,
                "structural kernel must decline a record whose newline lies past the two-block window"
            );
        }
        let mut fallback = ByteRecord::new();
        let parsed = try_parse_default_quoted_record_structural::<true>(&input, &mut fallback)
            .expect("the scalar fallback should parse a record past two blocks");
        assert_eq!(parsed, ControlFlow::Break(past_two_blocks.len()));
        assert_eq!(fallback.get(1), Some(field.as_slice()));
    }

    #[test]
    fn quoted_structural_record_falls_back_past_two_blocks() {
        if !try_parse_default_quoted_record_structural_available() {
            return;
        }
        let field = filler(b'x', 80);
        let mut record = b"a,\"".to_vec();
        record.extend_from_slice(&field);
        record.extend_from_slice(b"\",b\n");
        let mut output = ByteRecord::new();
        let parsed = try_parse_default_quoted_record_structural::<true>(&record, &mut output)
            .expect("the scalar fallback should parse a long record");
        assert_eq!(parsed, ControlFlow::Break(record.len()));
        assert_eq!(output.get(1), Some(field.as_slice()));
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "native tests check production-sized default limits; compact parser and streaming-limit tests are the manual Miri targets"
    )]
    fn quoted_prefix_accepts_fields_exactly_at_the_byte_limit() {
        let max_field = Limits::DEFAULT.max_field_bytes;

        let mut quoted = Vec::from(&b"\""[..]);
        quoted.extend(filler(b'x', max_field));
        quoted.extend_from_slice(b"\"\n");
        let mut quoted_output = ByteRecord::new();
        assert_eq!(
            try_parse_default_quoted_prefix::<true>(&quoted, &mut quoted_output),
            Some(ControlFlow::Break(quoted.len()))
        );
        assert_eq!(quoted_output.get(0).map(<[u8]>::len), Some(max_field));
    }

    // ── try_parse_named_dialect_record ───────────────────────────────────────

    #[test]
    fn named_dialect_record_ends_a_quoted_field_at_crlf() {
        let mut output = ByteRecord::new();
        let consumed = try_parse_named_dialect_record::<b',', false>(b"\"a\"\r\n", &mut output)
            .expect("quoted field followed by CRLF is a complete record");
        assert_eq!(consumed, 5);
        assert_eq!(output.get(0), Some(&b"a"[..]));
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "native tests check production-sized default limits; compact parser and streaming-limit tests are the manual Miri targets"
    )]
    fn named_dialect_record_bails_when_a_quoted_field_exceeds_the_byte_limit() {
        let max_field = Limits::DEFAULT.max_field_bytes;
        let mut input = Vec::with_capacity(max_field + 4);
        input.push(b'"');
        input.extend(filler(b'x', max_field + 1));
        input.extend_from_slice(b"\"\n");
        let mut output = ByteRecord::new();
        let result = try_parse_named_dialect_record::<b',', true>(&input, &mut output);
        assert!(result.is_none(), "an over-long quoted field must bail");
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "native tests check production-sized default limits; compact parser and streaming-limit tests are the manual Miri targets"
    )]
    fn named_dialect_record_bails_when_a_backslash_escape_pushes_a_field_over_the_byte_limit() {
        let max_field = Limits::DEFAULT.max_field_bytes;
        let mut input = Vec::with_capacity(max_field + 4);
        input.push(b'"');
        input.extend(filler(b'x', max_field - 1));
        input.extend_from_slice(b"\\\"\"\n");
        let mut output = ByteRecord::new();
        let result = try_parse_named_dialect_record::<b',', true>(&input, &mut output);
        assert!(
            result.is_none(),
            "a backslash escape that pushes a field over the byte limit must bail"
        );
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "native tests check production-sized default limits; compact parser and streaming-limit tests are the manual Miri targets"
    )]
    fn dialect_record_bails_when_a_doubled_quote_pushes_a_field_over_the_byte_limit() {
        let max_field = Limits::DEFAULT.max_field_bytes;
        let mut input = Vec::with_capacity(max_field + 4);
        input.push(b'"');
        input.extend(filler(b'x', max_field - 1));
        input.extend_from_slice(b"\"\"\"\n");
        let mut output = ByteRecord::new();
        let result = try_parse_dialect_record::<b';', true>(&input, &mut output);
        assert!(
            result.is_none(),
            "a doubled quote that pushes a field over the byte limit must bail"
        );
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "native tests check production-sized default limits; compact parser and streaming-limit tests are the manual Miri targets"
    )]
    fn named_dialect_record_bails_when_an_unquoted_field_exceeds_the_byte_limit() {
        // A trailing delimiter and newline terminate the record so the
        // byte-limit check is reached rather than bailing for lack of a
        // terminator.
        let max_field = Limits::DEFAULT.max_field_bytes;
        let mut input = filler(b'x', max_field + 1);
        input.extend_from_slice(b",z\n");
        let mut output = ByteRecord::new();
        let result = try_parse_named_dialect_record::<b',', true>(&input, &mut output);
        assert!(result.is_none(), "an over-long unquoted field must bail");
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "native tests check production-sized default limits; compact parser and streaming-limit tests are the manual Miri targets"
    )]
    fn named_dialect_limit_accounting_is_exact_and_observable() {
        let max_field = Limits::DEFAULT.max_field_bytes;

        let mut exact_plain = filler(b'x', max_field);
        exact_plain.push(b'\n');
        let mut output = ByteRecord::new();
        assert_eq!(
            try_parse_named_dialect_record::<b',', true>(&exact_plain, &mut output),
            Some(exact_plain.len())
        );
        assert_eq!(output.get(0).map(<[u8]>::len), Some(max_field));

        output.clear();
        assert_eq!(
            try_parse_named_dialect_record::<b',', true>(b"\"a\"\n", &mut output),
            Some(4),
            "the parser starts at the opening quote, not one byte into the field"
        );
        assert_eq!(output.get(0), Some(&b"a"[..]));

        let mut doubled_boundary = Vec::from(&b"\""[..]);
        doubled_boundary.extend(filler(b'x', max_field - 2));
        doubled_boundary.extend_from_slice(b"\"\"\"\n");
        output.clear();
        assert_eq!(
            try_parse_dialect_record::<b';', true>(&doubled_boundary, &mut output),
            Some(doubled_boundary.len()),
            "a doubled quote may end exactly on the raw-byte limit"
        );

        let mut backslash_boundary = Vec::from(&b"\""[..]);
        backslash_boundary.extend(filler(b'x', max_field - 2));
        backslash_boundary.extend_from_slice(b"\\\"\"\n");
        output.clear();
        assert_eq!(
            try_parse_named_dialect_record::<b',', true>(&backslash_boundary, &mut output),
            Some(backslash_boundary.len()),
            "a backslash escape may end exactly on the raw-byte limit"
        );

        let mut exact_doubled = Vec::from(&b"\""[..]);
        exact_doubled.extend(filler(b'x', max_field - 4));
        exact_doubled.extend_from_slice(b"\"\"yy\"\n");
        output.clear();
        assert_eq!(
            try_parse_dialect_record::<b';', true>(&exact_doubled, &mut output),
            Some(exact_doubled.len())
        );

        let mut over_doubled = Vec::from(&b"\""[..]);
        over_doubled.extend(filler(b'x', max_field - 4));
        over_doubled.extend_from_slice(b"\"\"yyy\"\n");
        output.clear();
        assert!(
            try_parse_dialect_record::<b';', true>(&over_doubled, &mut output).is_none(),
            "under-counting the two raw escape bytes would accept this field"
        );

        let mut exact_backslash = Vec::from(&b"\""[..]);
        exact_backslash.extend(filler(b'x', max_field - 4));
        exact_backslash.extend_from_slice(b"\\\"yy\"\n");
        output.clear();
        assert_eq!(
            try_parse_named_dialect_record::<b',', true>(&exact_backslash, &mut output),
            Some(exact_backslash.len())
        );

        let mut over_backslash = Vec::from(&b"\""[..]);
        over_backslash.extend(filler(b'x', max_field - 4));
        over_backslash.extend_from_slice(b"\\\"yyy\"\n");
        output.clear();
        assert!(
            try_parse_named_dialect_record::<b',', true>(&over_backslash, &mut output).is_none(),
            "under-counting the two raw escape bytes would accept this field"
        );

        let mut unchecked = Vec::from(&b"\""[..]);
        unchecked.extend(filler(b'x', max_field + 1));
        unchecked.extend_from_slice(b"\"\n");
        output.clear();
        assert_eq!(
            try_parse_named_dialect_record::<b',', false>(&unchecked, &mut output),
            Some(unchecked.len()),
            "the unchecked instantiation must not apply the default field limit"
        );
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "native tests check production-sized default limits; compact parser and streaming-limit tests are the manual Miri targets"
    )]
    fn named_dialect_record_bails_when_a_quoted_last_field_exceeds_the_field_count_limit() {
        let mut input = filler(b',', Limits::DEFAULT.max_fields);
        input.extend_from_slice(b"\"z\"\n");
        let mut output = ByteRecord::new();
        let result = try_parse_named_dialect_record::<b',', false>(&input, &mut output);
        assert!(result.is_none(), "a quoted field past the field-count limit must bail");
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "native tests check production-sized default limits; compact parser and streaming-limit tests are the manual Miri targets"
    )]
    fn named_dialect_record_bails_when_an_unquoted_last_field_exceeds_the_field_count_limit() {
        // The trailing newline lets the field actually terminate, so the
        // field-count check inside `finish_default_field` is reached.
        let mut input = filler(b',', Limits::DEFAULT.max_fields);
        input.extend_from_slice(b"z\n");
        let mut output = ByteRecord::new();
        let result = try_parse_named_dialect_record::<b',', false>(&input, &mut output);
        assert!(result.is_none(), "an unquoted field past the field-count limit must bail");
    }

    #[test]
    fn named_dialect_record_all_instantiations() {
        fn exercise_dialect_parser<const DELIM: u8, const CHECK_LIMIT: bool>() {
            let mut out = ByteRecord::new();
            // Quoted field followed by LF, CRLF, or delimiter + unquoted tail.
            out.clear();
            assert!(try_parse_named_dialect_record::<DELIM, CHECK_LIMIT>(b"\"hello\\\"world\"\n", &mut out).is_some());
            out.clear();
            assert!(try_parse_named_dialect_record::<DELIM, CHECK_LIMIT>(b"\"val\"\r\n", &mut out).is_some());
            let q_delim = format!("\"head\"{}tail\n", DELIM as char);
            out.clear();
            assert!(try_parse_named_dialect_record::<DELIM, CHECK_LIMIT>(q_delim.as_bytes(), &mut out).is_some());

            // Unquoted fields with CRLF, LF, or delimiter.
            out.clear();
            assert!(try_parse_named_dialect_record::<DELIM, CHECK_LIMIT>(b"abc\r\n", &mut out).is_some());
            out.clear();
            assert!(try_parse_named_dialect_record::<DELIM, CHECK_LIMIT>(b"abc\n", &mut out).is_some());
            let unq_delim = format!("abc{}def\n", DELIM as char);
            out.clear();
            assert!(try_parse_named_dialect_record::<DELIM, CHECK_LIMIT>(unq_delim.as_bytes(), &mut out).is_some());

            // Malformed or incomplete records must bail.
            for malformed in [
                b"\"a\"x\n".as_slice(),
                b"\"a\"\rx",
                b"\"a\"",
                b"\"unterminated",
                b"a\"b\n",
                b"",
                b"no_delim",
                b"\"a\\xb\"\n",
                b"\"a\\",
            ] {
                out.clear();
                assert!(try_parse_named_dialect_record::<DELIM, CHECK_LIMIT>(malformed, &mut out).is_none());
            }
            out.clear();
            assert!(try_parse_named_dialect_record::<DELIM, CHECK_LIMIT>(b"\"a\\\\b\"\n", &mut out).is_some());

            // Native tests retain production-sized limits. Compact cases retain every Miri instantiation.
            if !cfg!(miri) {
                let mut max_fields = vec![DELIM; Limits::DEFAULT.max_fields];
                max_fields.extend_from_slice(b"z\n");
                out.clear();
                assert!(try_parse_named_dialect_record::<DELIM, CHECK_LIMIT>(&max_fields, &mut out).is_none());

                max_fields.truncate(Limits::DEFAULT.max_fields);
                max_fields.extend_from_slice(b"\"z\"\n");
                out.clear();
                assert!(try_parse_named_dialect_record::<DELIM, CHECK_LIMIT>(&max_fields, &mut out).is_none());
            }

            if CHECK_LIMIT && !cfg!(miri) {
                let max_field = Limits::DEFAULT.max_field_bytes;
                let mut input = Vec::with_capacity(max_field + 5);

                input.push(b'"');
                input.extend(repeat_n(b'x', max_field + 1));
                input.extend_from_slice(b"\"\n");
                out.clear();
                assert!(try_parse_named_dialect_record::<DELIM, CHECK_LIMIT>(&input, &mut out).is_none());

                input.clear();
                input.extend(repeat_n(b'x', max_field + 1));
                input.push(DELIM);
                input.extend_from_slice(b"z\n");
                out.clear();
                assert!(try_parse_named_dialect_record::<DELIM, CHECK_LIMIT>(&input, &mut out).is_none());

                // Escape pushing field over limit.
                input.clear();
                input.push(b'"');
                input.extend(repeat_n(b'x', max_field - 1));
                input.extend_from_slice(b"\\\"\"\n");
                out.clear();
                assert!(try_parse_named_dialect_record::<DELIM, CHECK_LIMIT>(&input, &mut out).is_none());

                // Segment after escape exceeding remaining limit.
                input.clear();
                input.extend_from_slice(b"\"\\\\");
                input.extend(repeat_n(b'x', max_field));
                input.extend_from_slice(b"\"\n");
                out.clear();
                assert!(try_parse_named_dialect_record::<DELIM, CHECK_LIMIT>(&input, &mut out).is_none());
            }
        }

        exercise_dialect_parser::<b',', true>();
        exercise_dialect_parser::<b',', false>();
        exercise_dialect_parser::<b'\t', true>();
        exercise_dialect_parser::<b'\t', false>();
    }

    #[cfg(any(test, feature = "benchmarking"))]
    #[test]
    fn structural_counters_match_between_scalar_and_selected() {
        let count = search::count3_scalar(b',', b'"', b'\n', b"a,b\nc,\"d\"\n");
        assert_eq!(count, 6);
        let count_sel = search::count3(b',', b'"', b'\n', b"a,b\nc,\"d\"\n");
        assert_eq!(count_sel, 6);
    }

    #[test]
    fn quoted_and_record_prefix_adapters_report_control_flow() {
        let mut out_qp = ByteRecord::new();
        assert_eq!(
            try_parse_default_quoted_prefix::<true>(b"\"quoted\",plain\n", &mut out_qp),
            Some(ControlFlow::Continue(9))
        );
        assert_eq!(
            try_parse_default_quoted_prefix::<false>(b"\"quoted\"\n", &mut out_qp),
            Some(ControlFlow::Break(9))
        );

        let mut out_record = ByteRecord::new();
        assert_eq!(
            try_parse_record_prefix::<b',', true>(b"a,b\n", &mut out_record),
            Some(ControlFlow::Break(4))
        );
        assert_eq!(
            try_parse_record_prefix::<b',', false>(b"a,b\n", &mut out_record),
            Some(ControlFlow::Break(4))
        );
        assert!(try_parse_record_prefix::<b',', true>(b"\"unterminated", &mut out_record).is_none());
        assert!(try_parse_record_prefix::<b',', false>(b"\"unterminated", &mut out_record).is_none());
    }

    #[test]
    fn default_quoted_structural_adapter_handles_unchecked_and_fallback_paths() {
        let mut out = ByteRecord::new();
        assert_eq!(
            try_parse_default_quoted_record_structural::<false>(b"\"a,b\",c\n", &mut out),
            Some(ControlFlow::Break(8))
        );
        assert_eq!(out.iter().collect::<Vec<_>>(), [b"a,b".as_slice(), b"c"]);
        out.clear();
        assert!(try_parse_default_quoted_record_structural::<false>(b"\"unterminated", &mut out).is_none());
        out.clear();
        assert!(try_parse_default_quoted_record_structural::<true>(b"\"unterminated", &mut out).is_none());
    }
}
