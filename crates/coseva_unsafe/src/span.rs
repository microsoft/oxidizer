// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Byte spans into parser-owned storage.

use alloc::vec::Vec;
#[cfg(test)]
use core::cell::Cell;
use core::marker::PhantomData;
use core::num::NonZeroUsize;
use core::ops::Range;
use core::ptr::{self, NonNull};
use core::{fmt, mem, slice};

use crate::storage::{EndOffsets, RecordStorage};

#[cfg(test)]
std::thread_local! {
    static NULL_SCAN_FIELDS: Cell<usize> = const { Cell::new(0) };
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Source {
    Input,
    Scratch,
}

// The general `Span` representation stores full `start..end` ranges because
// deriving starts from end-only offsets regresses quoted, prose, and
// spreadsheet workloads; the plain-record fast path can store packed end
// offsets in `SpanStorage::plain_ends` and reconstruct full spans on demand.
/// Location of one field.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Span {
    start: usize,
    end: usize,
}

impl Span {
    /// High bit of `start`: input-vs-scratch source.
    const FLAG: usize = 1 << (usize::BITS - 1);
    /// Second-highest bit of `start`: explicit NULL marker.
    ///
    /// NULL fields always carry a zero-length range (`start == end`), so this
    /// bit never needs to be preserved across offset arithmetic; it is only
    /// ever set at construction time and cleared implicitly whenever a span
    /// is rebuilt from a non-NULL range.
    const NULL_FLAG: usize = 1 << (usize::BITS - 2);
    /// Largest offset representable without colliding with `FLAG` or
    /// `NULL_FLAG`.
    ///
    /// On 64-bit targets this is beyond any possible allocation, but on 32-bit
    /// targets it is `1 GiB - 1`, which a real document can exceed. Callers
    /// that build spans through the unchecked constructors must reject buffers
    /// longer than this before parsing.
    pub const MAX_OFFSET: usize = Self::NULL_FLAG - 1;

    const fn offset_fits(offset: usize) -> bool {
        offset <= Self::MAX_OFFSET
    }

    const fn bounded_offset(offset: usize) -> usize {
        if Self::offset_fits(offset) { offset } else { Self::MAX_OFFSET }
    }

    #[must_use]
    pub fn new(source: Source, range: Range<usize>, quoted: bool) -> Option<Self> {
        if range.start > range.end || range.end > Self::MAX_OFFSET {
            return None;
        }
        Some(Self::from_valid_range(source, range, quoted))
    }

    /// # Panics
    ///
    /// Panics when the range is inverted or an endpoint cannot be packed.
    #[must_use]
    pub fn from_valid_range(source: Source, range: Range<usize>, quoted: bool) -> Self {
        assert!(
            range.start <= range.end && range.end <= Self::MAX_OFFSET,
            "span range {}..{} is inverted or ends past the packed offset width {}, \
             so it would later resolve to the wrong bytes",
            range.start,
            range.end,
            Self::MAX_OFFSET
        );
        // SAFETY: the assertion establishes every packing precondition.
        unsafe { Self::from_range_unchecked(source, range, quoted) }
    }

    /// Pack `range` without checking it.
    ///
    /// # Safety
    ///
    /// `range.start <= range.end <= Span::MAX_OFFSET` must hold. A larger
    /// endpoint collides with the flag bits and decodes to a different range,
    /// and the span collections resolve stored spans with unchecked slicing
    /// that relies on every range being ordered.
    pub(crate) unsafe fn from_range_unchecked(source: Source, range: Range<usize>, quoted: bool) -> Self {
        let start = match source {
            Source::Input => range.start,
            Source::Scratch => range.start | Self::FLAG,
        };
        let end = if quoted { range.end | Self::FLAG } else { range.end };
        Self { start, end }
    }

    /// Construct a zero-length span for an explicit NULL field.
    ///
    /// NULL fields carry no bytes; `offset` is simply the cursor location at
    /// which the (empty) field would have started.
    ///
    /// # Panics
    ///
    /// Panics when `offset` cannot be packed.
    #[must_use]
    pub fn from_valid_null(source: Source, offset: usize) -> Self {
        assert!(offset <= Self::MAX_OFFSET, "NULL span offset exceeds the packed offset width");
        let start = match source {
            Source::Input => offset,
            Source::Scratch => offset | Self::FLAG,
        } | Self::NULL_FLAG;
        Self { start, end: offset }
    }

    #[must_use]
    pub const fn source(self) -> Source {
        if self.start & Self::FLAG == 0 {
            Source::Input
        } else {
            Source::Scratch
        }
    }

    const fn start(self) -> usize {
        self.start & !(Self::FLAG | Self::NULL_FLAG)
    }

    const fn end(self) -> usize {
        self.end & !Self::FLAG
    }

    /// The offset at which this field's bytes begin, within whichever buffer
    /// [`Self::source`] names.
    #[must_use]
    pub const fn start_offset(self) -> usize {
        self.start()
    }

    /// This field's byte range within whichever buffer [`Self::source`] names.
    #[must_use]
    pub const fn range(self) -> Range<usize> {
        self.start()..self.end()
    }

    #[must_use]
    pub const fn is_quoted(self) -> bool {
        self.end & Self::FLAG != 0
    }

    /// Whether this field is an explicit NULL rather than merely empty.
    #[must_use]
    pub const fn is_null(self) -> bool {
        self.start & Self::NULL_FLAG != 0
    }

    pub fn trim_ascii(&mut self, input: &[u8], scratch: &[u8]) {
        if self.is_null() {
            // NULL fields are always zero-length; there is nothing to trim.
            return;
        }
        let bytes = match self.source() {
            Source::Input => input,
            Source::Scratch => scratch,
        };
        let mut start = self.start();
        let mut end = self.end();
        // gamma::skip(cond.negate, reason = "mutation causes non-termination or unbounded resource use")
        while start < end && bytes[start].is_ascii_whitespace() {
            // gamma::skip(stmt.delete_assign, reason = "mutation causes non-termination or unbounded resource use")
            // gamma::skip(literal.int_decrement, reason = "mutation causes non-termination or unbounded resource use")
            // #[gamma::skip(stmt.delete_assign, reason = "interrupted campaign: timeout or out of memory")]
            // #[gamma::skip(literal.int_decrement, reason = "interrupted campaign: timeout or out of memory")]
            start += 1;
        }
        while end > start && bytes[end - 1].is_ascii_whitespace() {
            // gamma::skip(stmt.delete_assign, reason = "mutation causes non-termination or unbounded resource use")
            // gamma::skip(literal.int_decrement, reason = "mutation causes non-termination or unbounded resource use")
            // #[gamma::skip(stmt.delete_assign, reason = "interrupted campaign: timeout or out of memory")]
            // #[gamma::skip(literal.int_decrement, reason = "interrupted campaign: timeout or out of memory")]
            end -= 1;
        }
        let source = self.start & Self::FLAG;
        let quoted = self.end & Self::FLAG;
        self.start = start | source;
        self.end = end | quoted;
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SpanSet {
    spans: Vec<Span>,
    input_end: usize,
    scratch_end: usize,
}

impl SpanSet {
    // #[gamma::skip(fn_value.default, reason = "interrupted campaign: recursive Default implementation")]
    #[must_use]
    pub fn new() -> Self {
        Self {
            spans: Vec::new(),
            input_end: usize::MIN,
            scratch_end: usize::MIN,
        }
    }

    #[must_use]
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            spans: Vec::with_capacity(capacity),
            input_end: usize::MIN,
            scratch_end: usize::MIN,
        }
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.spans.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.spans.is_empty()
    }

    #[must_use]
    pub fn capacity(&self) -> usize {
        self.spans.capacity()
    }

    pub fn reserve(&mut self, additional: usize) {
        self.spans.reserve(additional);
    }

    pub fn shrink_to(&mut self, min_capacity: usize) {
        self.spans.shrink_to(min_capacity);
    }

    pub fn clear(&mut self) {
        self.spans.clear();
        self.rebuild_bounds();
    }

    pub fn truncate(&mut self, len: usize) {
        self.spans.truncate(len);
        self.rebuild_bounds();
    }

    #[inline(always)]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    pub fn push(&mut self, source: Source, range: Range<usize>, quoted: bool) {
        let span = Span::from_valid_range(source, range, quoted);
        self.include(span);
        self.spans.push(span);
    }

    #[inline(always)]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    pub fn try_push_bounded(
        &mut self,
        source: Source,
        range: Range<usize>,
        quoted: bool,
        max_fields: usize,
        max_field_bytes: usize,
    ) -> bool {
        let Some(field_len) = range.end.checked_sub(range.start) else {
            return false;
        };
        if self.len() >= max_fields || field_len > max_field_bytes || range.end > Span::MAX_OFFSET {
            return false;
        }
        // SAFETY: `checked_sub` proved `range.start <= range.end`, and the
        // check above proved `range.end <= Span::MAX_OFFSET`.
        let span = unsafe { Span::from_range_unchecked(source, range, quoted) };
        self.include(span);
        self.spans.push(span);
        true
    }

    #[inline(always)]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    pub fn push_null(&mut self, source: Source, offset: usize) {
        let span = Span::from_valid_null(source, offset);
        self.include(span);
        self.spans.push(span);
    }

    #[must_use]
    pub fn get(&self, index: usize) -> Option<&Span> {
        self.spans.get(index)
    }

    pub fn iter(&self) -> slice::Iter<'_, Span> {
        self.spans.iter()
    }

    /// # Panics
    ///
    /// Panics when the recorded bounds do not fit the supplied buffers.
    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "record construction must keep the once-per-view bounds proof out of field access"
    )]
    #[must_use]
    pub fn resolved<'record>(&'record self, input: &'record [u8], scratch: &'record [u8]) -> ResolvedSpans<'record> {
        assert!(
            self.input_end() <= input.len(),
            "span set does not fit the input buffer it is being resolved against"
        );
        assert!(
            self.scratch_end() == 0 || self.scratch_end() <= scratch.len(),
            "span set does not fit the scratch buffer it is being resolved against"
        );
        ResolvedSpans {
            input,
            scratch,
            repr: ResolvedRepr::Spans(&self.spans),
        }
    }

    /// # Panics
    ///
    /// Panics when the recorded bounds do not fit the supplied buffers.
    pub fn trim_ascii_where(&mut self, input: &[u8], scratch: &[u8], mut should_trim: impl FnMut(bool) -> bool) {
        assert!(
            self.input_end() <= input.len() && self.scratch_end() <= scratch.len(),
            "span set ends at input {} and scratch {}, past the {}-byte input or \
             {}-byte scratch buffer it is being trimmed against",
            self.input_end(),
            self.scratch_end(),
            input.len(),
            scratch.len()
        );
        for span in &mut self.spans {
            if should_trim(span.is_quoted()) {
                span.trim_ascii(input, scratch);
            }
        }
        self.rebuild_bounds();
    }

    /// # Panics
    ///
    /// Panics when the recorded input bound does not fit `input`.
    pub fn mark_input_nulls(&mut self, input: &[u8], mut is_null: impl FnMut(&[u8]) -> bool) {
        assert!(
            self.input_end() <= input.len(),
            "span set ends at input {}, past the {}-byte input buffer it is being marked against",
            self.input_end(),
            input.len()
        );
        let mut marked = false;
        for span in &mut self.spans {
            if !span.is_quoted() && span.source() == Source::Input {
                let range = span.range();
                if is_null(&input[range]) {
                    *span = Span::from_valid_null(Source::Input, span.start_offset());
                    marked = true;
                }
            }
        }
        if marked {
            self.rebuild_bounds();
        }
    }

    #[inline(always)]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    pub(crate) fn include(&mut self, span: Span) {
        let end = span.range().end;
        match span.source() {
            Source::Input => self.input_end = self.input_end.max(end),
            Source::Scratch => self.scratch_end = self.scratch_end.max(end),
        }
    }

    fn rebuild_bounds(&mut self) {
        let mut input_end = 0;
        let mut scratch_end = 0;
        for &span in &self.spans {
            let end = span.range().end;
            match span.source() {
                Source::Input => input_end = input_end.max(end),
                Source::Scratch => scratch_end = scratch_end.max(end),
            }
        }
        self.input_end = input_end;
        self.scratch_end = scratch_end;
    }

    #[inline(always)]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    fn input_end(&self) -> usize {
        self.input_end
    }

    #[inline(always)]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    fn scratch_end(&self) -> usize {
        self.scratch_end
    }
}

impl Default for SpanSet {
    fn default() -> Self {
        Self::new()
    }
}

impl<'set> IntoIterator for &'set SpanSet {
    type Item = &'set Span;
    type IntoIter = slice::Iter<'set, Span>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl<const N: usize> From<[Span; N]> for SpanSet {
    fn from(spans: [Span; N]) -> Self {
        let mut set = Self::with_capacity(N);
        for span in spans {
            set.include(span);
            set.spans.push(span);
        }
        set
    }
}

impl From<Vec<Span>> for SpanSet {
    fn from(spans: Vec<Span>) -> Self {
        let mut set = Self {
            spans,
            input_end: usize::MIN,
            scratch_end: usize::MIN,
        };
        set.rebuild_bounds();
        set
    }
}

/// Reusable storage that owns the scratch buffer its spans may reference.
///
/// Representation invariant: `plain_ends` selects the active representation.
/// - When `plain_ends` is empty, `spans` is authoritative.
/// - When `plain_ends` is non-empty, it holds a packed plain-record table with
///   one leading sentinel (`record_start.wrapping_sub(1)`) followed by one
///   exclusive end offset per field, so field `i` reconstructs as
///   `plain_ends[i].wrapping_add(1)..plain_ends[i + 1]`. `plain_nulls` is the
///   accompanying low-64-field NULL bitmap and travels with `plain_ends`.
///
/// Calling `materialize_plain_spans` converts the packed table and bitmap into
/// `spans`, then clears both `plain_ends` and `plain_nulls`.
pub struct SpanStorage {
    spans: Vec<Span>,
    plain_ends: Vec<usize>,
    plain_nulls: u64,
    scratch: Vec<u8>,
    input_len: NonZeroUsize,
}

impl fmt::Debug for SpanStorage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SpanStorage")
            .field("len", &self.len())
            .field("capacity", &self.capacity())
            .field("scratch_len", &self.scratch.len())
            .field("scratch_capacity", &self.scratch.capacity())
            .field("input_len", &self.input_len())
            .finish_non_exhaustive()
    }
}

impl SpanStorage {
    #[must_use]
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            spans: Vec::with_capacity(capacity),
            plain_ends: Vec::new(),
            plain_nulls: 0,
            scratch: Vec::new(),
            input_len: NonZeroUsize::MIN,
        }
    }

    /// Starts a new record bound to `input.len()` within `max_offset`.
    ///
    /// Returns `true` after clearing prior spans, packed plain endpoints,
    /// `plain_nulls`, and scratch contents while retaining allocated
    /// capacities and recording only `input.len()` (the input bytes are not
    /// copied; callers must supply an input of at least the recorded extent
    /// when calling [`Self::resolved`]).
    ///
    /// Returns `false` without modifying any existing storage state or the
    /// previously recorded input bound if `input.len()` exceeds
    /// `Span::bounded_offset(max_offset)` (that is, `max_offset.min(Span::MAX_OFFSET)`).
    #[inline]
    pub fn begin(&mut self, input: &[u8], max_offset: usize) -> bool {
        if input.len() > Span::bounded_offset(max_offset) {
            return false;
        }
        self.spans.clear();
        self.plain_ends.clear();
        self.plain_nulls = 0;
        self.scratch.clear();
        self.input_len = NonZeroUsize::new(
            input
                .len()
                .checked_add(1)
                .expect("a slice length leaves room for the bound sentinel"),
        )
        .expect("adding one makes the encoded input length nonzero");
        true
    }

    fn input_len(&self) -> usize {
        self.input_len.get() - 1
    }

    #[cold]
    #[inline(never)]
    fn materialize_plain_spans(&mut self) {
        #[cfg(test)]
        assert!(!self.plain_ends.is_empty(), "materialization requires a packed endpoint table");
        let count = self.plain_ends.len() - 1;
        let plain_nulls = self.plain_nulls;
        self.spans.reserve(count);
        for index in 0..count {
            let start = self.plain_ends[index].wrapping_add(1);
            let end = self.plain_ends[index + 1];
            let span = if index < 64 && ((plain_nulls >> index) & 1) != 0 {
                Span::from_valid_null(Source::Input, start)
            } else {
                // SAFETY: `plain_ends` only holds validated ordered offsets `<= input_len <= Span::MAX_OFFSET`.
                unsafe { Span::from_range_unchecked(Source::Input, start..end, false) }
            };
            self.spans.push(span);
        }
        self.plain_ends.clear();
        self.plain_nulls = 0;
    }

    #[expect(clippy::len_without_is_empty, reason = "the private engine only needs the field count")]
    #[inline]
    #[must_use]
    pub fn len(&self) -> usize {
        if self.plain_ends.is_empty() {
            self.spans.len()
        } else {
            self.plain_ends.len() - 1
        }
    }

    #[must_use]
    pub fn capacity(&self) -> usize {
        self.spans.capacity().max(self.plain_ends.capacity())
    }

    #[must_use]
    pub fn scratch_capacity(&self) -> usize {
        self.scratch.capacity()
    }

    #[must_use]
    pub fn scratch_len(&self) -> usize {
        self.scratch.len()
    }

    pub fn reserve(&mut self, additional: usize) {
        self.spans.reserve(additional);
    }

    pub fn shrink_to(&mut self, min_capacity: usize) {
        self.spans.shrink_to(min_capacity);
        self.plain_ends.shrink_to(min_capacity);
    }

    pub fn shrink_scratch_to(&mut self, min_capacity: usize) {
        self.scratch.shrink_to(min_capacity);
    }

    pub fn clear(&mut self) {
        self.spans.clear();
        self.plain_ends.clear();
        self.plain_nulls = 0;
        self.scratch.clear();
        self.input_len = NonZeroUsize::MIN;
    }

    #[expect(
        clippy::iter_without_into_iter,
        reason = "iteration is an internal parser operation, not a collection API"
    )]
    #[must_use]
    pub fn iter(&self) -> ResolvedSpanValues<'_> {
        if self.plain_ends.is_empty() {
            ResolvedSpanValues(ResolvedSpanValuesInner::Spans(self.spans.iter()))
        } else {
            ResolvedSpanValues(ResolvedSpanValuesInner::Plain {
                ends: &self.plain_ends,
                nulls: self.plain_nulls,
                index: 0,
            })
        }
    }

    pub fn scratch_push(&mut self, byte: u8) {
        self.scratch.push(byte);
    }

    pub fn scratch_reserve(&mut self, additional: usize) {
        self.scratch.reserve(additional);
    }

    pub fn scratch_extend_from_slice(&mut self, bytes: &[u8]) {
        self.scratch.extend_from_slice(bytes);
    }

    /// Appends `prefix`, one unescaped `byte`, and `suffix` to scratch.
    ///
    /// Uses a single capacity check and length update across all three writes.
    #[inline]
    pub fn scratch_extend_unescaped_single(&mut self, prefix: &[u8], byte: u8, suffix: &[u8]) {
        let total = prefix.len() + 1 + suffix.len();
        self.scratch.reserve(total);
        let start = self.scratch.len();
        let spare = &mut self.scratch.spare_capacity_mut()[..total];
        let (prefix_dst, rest) = spare.split_at_mut(prefix.len());
        prefix_dst.write_copy_of_slice(prefix);
        rest[0].write(byte);
        rest[1..].write_copy_of_slice(suffix);
        // SAFETY: the initialized prefix, byte, and suffix cover exactly `total` spare bytes.
        unsafe {
            self.scratch.set_len(start + total);
        }
    }

    pub fn clear_spans(&mut self) {
        self.spans.clear();
        self.plain_ends.clear();
        self.plain_nulls = 0;
    }

    #[inline(always)]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    pub fn try_push_input_bounded(&mut self, range: Range<usize>, quoted: bool, max_fields: usize, max_field_bytes: usize) -> bool {
        if !self.plain_ends.is_empty() {
            self.materialize_plain_spans();
        }
        let Some(field_len) = range.end.checked_sub(range.start) else {
            return false;
        };
        if self.len() >= max_fields || field_len > max_field_bytes || range.end > self.input_len() {
            return false;
        }
        // SAFETY: `checked_sub` proved `range.start <= range.end`, and the
        // checks above bound `range.end` by the input length, which `begin`
        // proved is at most `Span::MAX_OFFSET`.
        self.spans.push(unsafe { Span::from_range_unchecked(Source::Input, range, quoted) });
        true
    }

    #[inline(always)]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    pub fn try_push_scratch_bounded(&mut self, range: Range<usize>, quoted: bool, max_fields: usize, max_field_bytes: usize) -> bool {
        if !self.plain_ends.is_empty() {
            self.materialize_plain_spans();
        }
        let Some(field_len) = range.end.checked_sub(range.start) else {
            return false;
        };
        if self.len() >= max_fields || field_len > max_field_bytes || range.end > self.scratch.len() || range.end > self.input_len() {
            return false;
        }
        // SAFETY: `checked_sub` proved `range.start <= range.end`, and the
        // checks above bound `range.end` by the input length, which `begin`
        // proved is at most `Span::MAX_OFFSET`. The range also lies in
        // scratch, which this storage owns for as long as the span survives.
        self.spans
            .push(unsafe { Span::from_range_unchecked(Source::Scratch, range, quoted) });
        true
    }

    pub fn push_null(&mut self, offset: usize) {
        if !self.plain_ends.is_empty() {
            self.materialize_plain_spans();
        }
        assert!(
            offset <= self.input_len(),
            "NULL span offset {offset} lies past the {}-byte input the storage began with",
            self.input_len()
        );
        self.spans.push(Span::from_valid_null(Source::Input, offset));
    }

    pub fn trim_ascii_where(&mut self, input: &[u8], mut should_trim: impl FnMut(bool) -> bool) {
        assert!(
            self.input_len() <= input.len(),
            "span storage began with {} input bytes but is being trimmed against {}",
            self.input_len(),
            input.len()
        );
        if !self.plain_ends.is_empty() {
            self.materialize_plain_spans();
        }
        for span in &mut self.spans {
            if should_trim(span.is_quoted()) {
                span.trim_ascii(input, &self.scratch);
            }
        }
    }

    #[inline]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "grouped pointer and SIMD operations share a single verified safety precondition"
    )]
    pub fn mark_input_nulls_empty(&mut self) {
        if !self.plain_ends.is_empty() {
            let count = self.plain_ends.len() - 1;
            let mut nulls = 0_u64;
            let mut high_null = false;
            let ptr = self.plain_ends.as_ptr();
            let mut index = 0;
            #[cfg(test)]
            let mut scanned = 0;
            while index < count {
                #[cfg(test)]
                {
                    scanned += 1;
                    NULL_SCAN_FIELDS.set(NULL_SCAN_FIELDS.get() + 1);
                    assert!(scanned <= count, "empty NULL scan must make endpoint progress");
                }
                #[cfg(test)]
                assert!(
                    index + 1 < self.plain_ends.len(),
                    "plain NULL scan exceeds its readable endpoint table"
                );
                // SAFETY: `index + 1 < self.plain_ends.len()`.
                let (start, end) = unsafe { ((*ptr.add(index)).wrapping_add(1), *ptr.add(index + 1)) };
                if start == end {
                    if index < 64 {
                        nulls |= 1_u64 << index;
                    } else {
                        high_null = true;
                        break;
                    }
                }
                // #[gamma::skip(literal.int_decrement, stmt.delete_assign, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
                index += 1;
            }
            if !high_null {
                self.plain_nulls = nulls;
                return;
            }
            self.plain_nulls = nulls;
            self.materialize_plain_spans();
            // #[gamma::skip(literal.int_decrement, literal.int_to_one, literal.int_to_zero, tag = "equivalent", reason = "materialization produces only unquoted Input spans; revisiting any low empty field only reapplies the identical NULL encoding already preserved from the bitmap")]
            for span in &mut self.spans[64..] {
                if span.start() == span.end() {
                    *span = Span::from_valid_null(Source::Input, span.start_offset());
                }
            }
            return;
        }
        for span in &mut self.spans {
            if !span.is_quoted() && span.source() == Source::Input && span.start() == span.end() {
                *span = Span::from_valid_null(Source::Input, span.start_offset());
            }
        }
    }

    #[inline]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "grouped pointer and SIMD operations share a single verified safety precondition"
    )]
    pub fn mark_input_nulls_mysql(&mut self, input: &[u8]) {
        assert!(
            self.input_len() <= input.len(),
            "span storage began with {} input bytes but is being marked against {}",
            self.input_len(),
            input.len()
        );
        if !self.plain_ends.is_empty() {
            let count = self.plain_ends.len() - 1;
            let ptr = self.plain_ends.as_ptr();
            let mut found = false;
            let mut index = 0;
            #[cfg(test)]
            let mut scanned = 0;
            while index < count {
                #[cfg(test)]
                {
                    scanned += 1;
                    NULL_SCAN_FIELDS.set(NULL_SCAN_FIELDS.get() + 1);
                    assert!(scanned <= count, "MySQL NULL scan must make endpoint progress");
                }
                #[cfg(test)]
                assert!(
                    index + 1 < self.plain_ends.len(),
                    "MySQL NULL scan exceeds its readable endpoint table"
                );
                // SAFETY: `index + 1 < self.plain_ends.len()` and `end <= self.input_len() <= input.len()`.
                let (start, end) = unsafe { ((*ptr.add(index)).wrapping_add(1), *ptr.add(index + 1)) };
                if end - start == 2 {
                    // SAFETY: `end - start == 2` and `end <= self.input_len() <= input.len()`,
                    // so `start` and `start + 1` lie within `input`.
                    let is_backslash_n = unsafe { *input.get_unchecked(start) == b'\\' && *input.get_unchecked(start + 1) == b'N' };
                    if is_backslash_n {
                        found = true;
                        break;
                    }
                }
                index += 1;
            }
            if !found {
                return;
            }
            self.materialize_plain_spans();
        }
        for span in &mut self.spans {
            if !span.is_quoted() && span.source() == Source::Input {
                let start = span.start();
                let end = span.end();
                if end - start == 2 {
                    // SAFETY: `span` is a validated `Source::Input` span with `end - start == 2`
                    // and `end <= self.input_len() <= input.len()`, so `start` and `start + 1`
                    // lie within `input`.
                    let is_backslash_n = unsafe { *input.get_unchecked(start) == b'\\' && *input.get_unchecked(start + 1) == b'N' };
                    if is_backslash_n {
                        *span = Span::from_valid_null(Source::Input, span.start_offset());
                    }
                }
            }
        }
    }

    pub fn mark_input_nulls(&mut self, input: &[u8], mut is_null: impl FnMut(&[u8]) -> bool) {
        assert!(
            self.input_len() <= input.len(),
            "span storage began with {} input bytes but is being marked against {}",
            self.input_len(),
            input.len()
        );
        if !self.plain_ends.is_empty() {
            self.materialize_plain_spans();
        }
        for span in &mut self.spans {
            if !span.is_quoted() && span.source() == Source::Input {
                let range = span.range();
                if is_null(&input[range]) {
                    *span = Span::from_valid_null(Source::Input, span.start_offset());
                }
            }
        }
    }

    #[cfg(any(test, all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")))]
    pub(crate) fn spans_mut(&mut self) -> &mut Vec<Span> {
        if !self.plain_ends.is_empty() {
            self.materialize_plain_spans();
        }
        &mut self.spans
    }

    #[cfg(target_arch = "x86_64")]
    pub(crate) fn plain_parts_mut(&mut self) -> (&mut Vec<usize>, &mut Vec<Span>) {
        (&mut self.plain_ends, &mut self.spans)
    }

    pub(crate) fn parts_mut(&mut self) -> (&mut Vec<Span>, &mut Vec<u8>) {
        if !self.plain_ends.is_empty() {
            self.materialize_plain_spans();
        }
        (&mut self.spans, &mut self.scratch)
    }

    pub(crate) fn accepts_input(&self, input: &[u8]) -> bool {
        input.len() <= self.input_len()
    }

    #[inline(always)]
    #[expect(clippy::inline_always, reason = "cursor filtering resolves one field in its per-record hot loop")]
    #[must_use]
    pub fn get<'record>(&'record self, input: &'record [u8], index: usize) -> Option<&'record [u8]> {
        if !self.plain_ends.is_empty() {
            let len = self.plain_ends.len() - 1;
            if index >= len {
                return None;
            }
            // SAFETY: `index < self.plain_ends.len() - 1`, so `index` is in bounds.
            let start = unsafe { *self.plain_ends.get_unchecked(index) }.wrapping_add(1);
            // SAFETY: `index + 1 < self.plain_ends.len()`, so `index + 1` is in bounds.
            let end = unsafe { *self.plain_ends.get_unchecked(index + 1) };
            if end > input.len() {
                return None;
            }
            // SAFETY: `plain_ends` only stores ordered offsets and `end <= input.len()`.
            return Some(unsafe { input.get_unchecked(start..end) });
        }
        let span = *self.spans.get(index)?;
        if span.source() == Source::Scratch {
            return Some(resolve_span(input, &self.scratch, span));
        }
        if span.end() > input.len() {
            return None;
        }
        let range = span.start()..span.end();
        // SAFETY: `SpanStorage` only contains ordered ranges, and the check
        // above establishes the external input's remaining bound.
        Some(unsafe { input.get_unchecked(range) })
    }

    /// Resolve a previously completed record against another view of its
    /// original input extent.
    ///
    /// # Panics
    ///
    /// Panics when `input` is shorter than the input bound established when
    /// the record was parsed.
    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "reusing a materialized cursor record must keep its single input proof in the caller"
    )]
    #[must_use]
    pub fn resolved<'record>(&'record self, input: &'record [u8]) -> ResolvedSpans<'record> {
        assert!(
            self.input_len() <= input.len(),
            "span storage does not fit the input buffer it is being resolved against"
        );
        let repr = if self.plain_ends.is_empty() {
            ResolvedRepr::Spans(&self.spans)
        } else {
            ResolvedRepr::Plain {
                ends: &self.plain_ends,
                nulls: self.plain_nulls,
            }
        };
        ResolvedSpans {
            input,
            scratch: &self.scratch,
            repr,
        }
    }
}

/// Field lookup source shared by byte projections over owned and lending
/// records.
#[derive(Clone, Copy, Debug)]
pub struct ResolvedSource<'record> {
    bytes: NonNull<u8>,
    /// Pointer to `ends: *const usize` when `fast_len > 0`, or
    /// `spans: *const Span` when `slow_len > 0`.
    table: *const u8,
    /// Number of indexed fields for `RecordStorage`/`Plain`, or `0` for
    /// `Spans`.
    fast_len: usize,
    /// Number of indexed `Span` fields for `Spans`, or `0` for
    /// `RecordStorage`/`Plain`. Comparing `index < slow_len` depends on
    /// `index`, so loop unswitching does not duplicate callers while
    /// constant `slow_len == 0` eliminates the slow path after inlining.
    slow_len: usize,
    /// Start-offset bias (`0` for `RecordStorage`, `1` for `Plain`).
    bias: usize,
    scratch: *const u8,
    _marker: PhantomData<&'record [u8]>,
}

// SAFETY: `ResolvedSource<'record>` only holds shared read-only pointers
// derived from immutable `&'record` data.
unsafe impl Send for ResolvedSource<'_> {}
// SAFETY: `ResolvedSource<'record>` only exposes shared reads through `&self`.
unsafe impl Sync for ResolvedSource<'_> {}

impl<'record> ResolvedSource<'record> {
    #[inline(always)]
    #[must_use]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    pub fn from_record(storage: &'record RecordStorage) -> Self {
        let (bytes, ends, len) = storage.fields_ref().into_raw_parts();
        // SAFETY: `RecordFieldsRef` derives `bytes` from a `Vec<u8>` pointer,
        // which is always non-null.
        let bytes = unsafe { NonNull::new_unchecked(bytes.cast_mut()) };
        Self {
            bytes,
            table: ends.cast::<u8>(),
            fast_len: len,
            slow_len: 0,
            bias: 0,
            scratch: ptr::null(),
            _marker: PhantomData,
        }
    }

    #[inline(always)]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    #[expect(
        clippy::cast_ptr_alignment,
        reason = "table points to an aligned usize or Span slice selected by fast_len/slow_len"
    )]
    #[must_use]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "grouped pointer and SIMD operations share a single verified safety precondition"
    )]
    pub fn get(&self, index: usize) -> Option<&'record [u8]> {
        if index < self.fast_len {
            // SAFETY: `fast_len > 0` only for `RecordStorage` and `Plain`, where
            // `table` points to `ends` of length `fast_len + 1`, `bias` is the
            // start bias (`0` or `1`), and `start..end` lies within `bytes`.
            unsafe {
                let ends = self.table.cast::<usize>().add(index);
                let start = (*ends).wrapping_add(self.bias);
                let end = *ends.add(1);
                return Some(slice::from_raw_parts(self.bytes.add(start).as_ptr(), end - start));
            }
        }
        if index < self.slow_len {
            // SAFETY: `slow_len > 0` only for `Spans`, where `table` points to
            // `slow_len` validated `Span`s over `bytes` (`input`) and `scratch`.
            return Some(unsafe { resolve_spans_slow(self.bytes.as_ptr(), self.scratch, self.table.cast::<Span>(), index) });
        }
        None
    }
}

#[cold]
#[inline(never)]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
unsafe fn resolve_spans_slow<'record>(input: *const u8, scratch: *const u8, spans: *const Span, index: usize) -> &'record [u8] {
    // SAFETY: Caller verified `index < slow_len` and `spans` points to
    // validated `Span`s over `input` and `scratch` that outlive `'record`.
    unsafe {
        let span = *spans.add(index);
        let base = match span.source() {
            Source::Input => input,
            Source::Scratch => scratch,
        };
        let start = span.start();
        let end = span.end();
        slice::from_raw_parts(base.add(start), end - start)
    }
}

#[derive(Clone, Copy)]
enum ResolvedRepr<'record> {
    Plain { ends: &'record [usize], nulls: u64 },
    Spans(&'record [Span]),
}

#[derive(Clone, Copy)]
pub struct ResolvedSpans<'record> {
    input: &'record [u8],
    scratch: &'record [u8],
    repr: ResolvedRepr<'record>,
}

impl fmt::Debug for ResolvedSpans<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mode = match self.repr {
            ResolvedRepr::Plain { .. } => "plain",
            ResolvedRepr::Spans(_) => "spans",
        };
        f.debug_struct("ResolvedSpans")
            .field("len", &self.len())
            .field("input_len", &self.input.len())
            .field("scratch_len", &self.scratch.len())
            .field("mode", &mode)
            .finish_non_exhaustive()
    }
}

impl<'record> ResolvedSpans<'record> {
    #[inline]
    #[must_use]
    pub const fn len(&self) -> usize {
        match self.repr {
            ResolvedRepr::Plain { ends, .. } => ends.len() - 1,
            ResolvedRepr::Spans(spans) => spans.len(),
        }
    }

    #[inline]
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "field access must retain the pre-extraction zero-cost span resolution"
    )]
    #[must_use]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "grouped pointer and SIMD operations share a single verified safety precondition"
    )]
    pub fn get(&self, index: usize) -> Option<&'record [u8]> {
        match self.repr {
            ResolvedRepr::Plain { ends, .. } => {
                let len = ends.len() - 1;
                if index >= len {
                    return None;
                }
                // SAFETY: `index + 1 < ends.len()`, and `resolved()` validated `input.len()`.
                unsafe {
                    let start = (*ends.get_unchecked(index)).wrapping_add(1);
                    let end = *ends.get_unchecked(index + 1);
                    Some(self.input.get_unchecked(start..end))
                }
            }
            ResolvedRepr::Spans(spans) => {
                let span = *spans.get(index)?;
                Some(resolve_span(self.input, self.scratch, span))
            }
        }
    }

    #[inline(always)]
    #[must_use]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    pub fn into_source(self) -> ResolvedSource<'record> {
        // SAFETY: `self.input` is a valid slice reference, so its pointer is non-null.
        let bytes = unsafe { NonNull::new_unchecked(self.input.as_ptr().cast_mut()) };
        match self.repr {
            ResolvedRepr::Plain { ends, .. } => ResolvedSource {
                bytes,
                table: ends.as_ptr().cast::<u8>(),
                fast_len: ends.len() - 1,
                slow_len: 0,
                bias: 1,
                scratch: ptr::null(),
                _marker: PhantomData,
            },
            ResolvedRepr::Spans(spans) => ResolvedSource {
                bytes,
                table: spans.as_ptr().cast::<u8>(),
                fast_len: 0,
                slow_len: spans.len(),
                bias:
                // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "this representation always has fast_len zero, so get either uses Span entries without bias or returns None for an empty table")]
                0,
                scratch: self.scratch.as_ptr(),
                _marker: PhantomData,
            },
        }
    }

    #[inline]
    #[must_use]
    pub const fn fields(self) -> ResolvedSpanIter<'record> {
        let repr = match self.repr {
            ResolvedRepr::Plain { ends, .. } => {
                let ptr = ends.as_ptr();
                ResolvedSpanIterRepr::Plain {
                    current: ptr.wrapping_add(1),
                    end: ptr.wrapping_add(ends.len()),
                }
            }
            ResolvedRepr::Spans(spans) => {
                let current = spans.as_ptr();
                ResolvedSpanIterRepr::Spans {
                    current,
                    end: current.wrapping_add(spans.len()),
                }
            }
        };
        ResolvedSpanIter {
            input: self.input,
            scratch: self.scratch,
            repr,
            marker: PhantomData,
            #[cfg(test)]
            remaining_limit: match self.repr {
                ResolvedRepr::Plain { ends, .. } => ends.len() - 1,
                ResolvedRepr::Spans(spans) => spans.len(),
            },
        }
    }

    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "owned-record materialization resolves every field in its hot loop"
    )]
    #[must_use]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "grouped pointer and SIMD operations share a single verified safety precondition"
    )]
    pub fn get_entry(&self, index: usize) -> Option<(&'record [u8], bool)> {
        match self.repr {
            ResolvedRepr::Plain { ends, nulls } => {
                let len = ends.len() - 1;
                if index >= len {
                    return None;
                }
                // SAFETY: `index + 1 < ends.len()`, and `resolved()` validated `input.len()`.
                unsafe {
                    let start = (*ends.get_unchecked(index)).wrapping_add(1);
                    let end = *ends.get_unchecked(index + 1);
                    let is_null = index < 64 && ((nulls >> index) & 1) != 0;
                    Some((self.input.get_unchecked(start..end), is_null))
                }
            }
            ResolvedRepr::Spans(spans) => {
                let span = *spans.get(index)?;
                Some((resolve_span(self.input, self.scratch, span), span.is_null()))
            }
        }
    }

    #[inline]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "grouped pointer and SIMD operations share a single verified safety precondition"
    )]
    pub fn copy_into_storage(&self, output: &mut RecordStorage, reserve_bytes: usize) {
        let fields = self.len();
        output.clear();
        output.reserve(fields, reserve_bytes);
        if fields == 0 {
            return;
        }
        match self.repr {
            ResolvedRepr::Plain { ends: ends_in, nulls } => {
                {
                    let mut writer = StorageCopyWriter::new(output);
                    let input = self.input;
                    let mut index = 0_usize;
                    while index < fields {
                        // SAFETY: `index + 1 < ends_in.len()` and `resolved()` validated `input.len()`.
                        let field = unsafe {
                            let start = (*ends_in.get_unchecked(index)).wrapping_add(1);
                            let end = *ends_in.get_unchecked(index + 1);
                            input.get_unchecked(start..end)
                        };
                        writer.append_field(index, field);
                        // #[gamma::skip(literal.int_decrement, stmt.delete_assign, tag = "outofmem", reason = "written by cargo gamma suppress 2026-12-11")]
                        index += 1;
                    }
                    writer.finish(fields);
                }
                let mut rem_nulls = nulls;
                while rem_nulls != 0 {
                    let index = rem_nulls.trailing_zeros() as usize;
                    // #[gamma::skip(arith.sub_to_add, arith.sub_to_div, assign.and_to_or, literal.int_decrement, stmt.delete_assign, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
                    rem_nulls &= rem_nulls - 1;
                    output.set_null_bit(index, true);
                }
            }
            ResolvedRepr::Spans(spans) => {
                let mut low_nulls = 0_u64;
                let mut high_null = false;
                {
                    let mut writer = StorageCopyWriter::new(output);
                    let input = self.input;
                    let scratch = self.scratch;
                    for (index, &span) in spans.iter().enumerate() {
                        if span.is_null() {
                            if index < 64 {
                                low_nulls |= 1_u64 << index;
                            } else {
                                high_null = true;
                            }
                            writer.append_empty(index);
                        } else {
                            writer.append_field(index, resolve_span(input, scratch, span));
                        }
                    }
                    writer.finish(fields);
                }
                while low_nulls != 0 {
                    let index = low_nulls.trailing_zeros() as usize;
                    // #[gamma::skip(arith.sub_to_add, arith.sub_to_div, assign.and_to_or, literal.int_decrement, stmt.delete_assign, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
                    low_nulls &= low_nulls - 1;
                    output.set_null_bit(index, true);
                }
                if high_null {
                    for (offset, &span) in spans[64..].iter().enumerate() {
                        if span.is_null() {
                            output.set_null_bit(64 + offset, true);
                        }
                    }
                }
            }
        }
    }

    #[inline]
    #[must_use]
    pub fn is_null(&self, index: usize) -> Option<bool> {
        match self.repr {
            ResolvedRepr::Plain { ends, nulls } => (index < ends.len() - 1).then(|| index < 64 && ((nulls >> index) & 1) != 0),
            ResolvedRepr::Spans(spans) => spans.get(index).map(|span| span.is_null()),
        }
    }

    #[inline(always)]
    #[must_use]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    pub fn field_is_null(&self, index: usize) -> bool {
        match self.repr {
            ResolvedRepr::Plain { nulls, .. } => index < 64 && ((nulls >> index) & 1) != 0,
            ResolvedRepr::Spans(spans) => spans.get(index).is_some_and(|span| span.is_null()),
        }
    }

    #[must_use]
    pub fn source(&self, index: usize) -> Option<Source> {
        match self.repr {
            ResolvedRepr::Plain { ends, .. } => (index < ends.len() - 1).then_some(Source::Input),
            ResolvedRepr::Spans(spans) => spans.get(index).map(|span| span.source()),
        }
    }

    #[must_use]
    pub fn span_iter(&self) -> ResolvedSpanValues<'record> {
        match self.repr {
            ResolvedRepr::Plain { ends, nulls } => ResolvedSpanValues(ResolvedSpanValuesInner::Plain { ends, nulls, index: 0 }),
            ResolvedRepr::Spans(spans) => ResolvedSpanValues(ResolvedSpanValuesInner::Spans(spans.iter())),
        }
    }

    #[inline]
    #[must_use]
    pub fn nulls(&self) -> ResolvedNullIter<'record> {
        match self.repr {
            ResolvedRepr::Plain { ends, nulls } => ResolvedNullIter::Plain {
                remaining: ends.len() - 1,
                nulls,
            },
            ResolvedRepr::Spans(spans) => ResolvedNullIter::Spans(spans.iter()),
        }
    }
}

/// Shared output-buffer writer for `ResolvedSpans::copy_into_storage`.
struct StorageCopyWriter<'output> {
    bytes: &'output mut Vec<u8>,
    ends: &'output mut EndOffsets,
    bytes_len: usize,
    bytes_cap: usize,
    bytes_ptr: *mut u8,
    ends_ptr: *mut usize,
}

impl<'output> StorageCopyWriter<'output> {
    #[inline]
    fn new(output: &'output mut RecordStorage) -> Self {
        let (bytes, ends) = output.parts_mut();
        let bytes_cap = bytes.capacity();
        let bytes_ptr = bytes.as_mut_ptr();
        let ends_ptr = ends.as_mut_ptr();
        Self {
            bytes,
            ends,
            bytes_len: 0,
            bytes_cap,
            bytes_ptr,
            ends_ptr,
        }
    }

    #[inline]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "grouped pointer and SIMD operations share a single verified safety precondition"
    )]
    fn append_field(&mut self, index: usize, field: &[u8]) {
        let flen = field.len();
        // #[gamma::skip(cond.always_true, relational.lt_to_le, tag = "equivalent", reason = "when capacity already suffices Vec::reserve is a no-op; refreshing its unchanged pointer/capacity and publishing the already initialized prefix has no additional effect")]
        if self.bytes_cap - self.bytes_len < flen {
            // SAFETY: `self.bytes_len` bytes are initialized.
            unsafe { self.bytes.set_len(self.bytes_len) };
            self.bytes.reserve(flen);
            self.bytes_cap = self.bytes.capacity();
            self.bytes_ptr = self.bytes.as_mut_ptr();
        }
        // SAFETY: `field` is a shared readable slice from the source input or
        // scratch buffer, while `self.bytes` is exclusively borrowed from
        // `&mut RecordStorage`, so the `flen`-byte source and destination
        // ranges are disjoint. `self.bytes_len + flen <= self.bytes_cap` and
        // `index < self.ends.capacity()`.
        unsafe {
            // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "the zero-length copy accepts the valid nonnull one-past pointers, writes nothing, and adds zero to bytes_len")]
            if flen != 0 {
                crate::bytes::copy_short_nonoverlapping_scalar(field.as_ptr(), self.bytes_ptr.add(self.bytes_len), flen);
                self.bytes_len += flen;
            }
            self.ends_ptr.add(index).write(self.bytes_len);
        }
    }

    #[inline]
    fn append_empty(&mut self, index: usize) {
        // SAFETY: `index < fields <= self.ends.capacity()`.
        let slot = unsafe { self.ends_ptr.add(index) };
        // SAFETY: `slot` points to valid, writable, properly aligned uninitialized memory within `self.ends`.
        unsafe { slot.write(self.bytes_len) };
    }

    #[inline]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "grouped pointer and SIMD operations share a single verified safety precondition"
    )]
    fn finish(self, fields: usize) {
        // SAFETY: `self.bytes_len` bytes and `fields` end offsets are initialized.
        unsafe {
            self.bytes.set_len(self.bytes_len);
            self.ends.set_len(fields);
        }
    }
}

/// Iterator over [`Span`] values produced by [`SpanStorage::iter`] and
/// [`ResolvedSpans::span_iter`].
#[derive(Clone, Debug)]
pub struct ResolvedSpanValues<'record>(ResolvedSpanValuesInner<'record>);

#[derive(Clone, Debug)]
enum ResolvedSpanValuesInner<'record> {
    Plain { ends: &'record [usize], nulls: u64, index: usize },
    Spans(slice::Iter<'record, Span>),
}

impl Iterator for ResolvedSpanValues<'_> {
    type Item = Span;

    fn next(&mut self) -> Option<Self::Item> {
        match &mut self.0 {
            ResolvedSpanValuesInner::Plain { ends, nulls, index } => {
                if *index >= ends.len().saturating_sub(1) {
                    return None;
                }
                let i = *index;
                let start = ends[i].wrapping_add(1);
                let end = ends[i + 1];
                *index = i + 1;
                if i < 64 && ((*nulls >> i) & 1) != 0 {
                    Some(Span::from_valid_null(Source::Input, start))
                } else {
                    Some(Span::from_valid_range(Source::Input, start..end, false))
                }
            }
            ResolvedSpanValuesInner::Spans(iter) => iter.next().copied(),
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let len = match &self.0 {
            ResolvedSpanValuesInner::Plain { ends, index, .. } => ends.len().saturating_sub(1).saturating_sub(*index),
            ResolvedSpanValuesInner::Spans(iter) => iter.len(),
        };
        (len, Some(len))
    }
}

impl ExactSizeIterator for ResolvedSpanValues<'_> {}

#[derive(Clone, Debug)]
pub enum ResolvedNullIter<'record> {
    Plain { remaining: usize, nulls: u64 },
    Spans(slice::Iter<'record, Span>),
}

impl Iterator for ResolvedNullIter<'_> {
    type Item = bool;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        #[cfg(test)]
        let before = self.len();
        let result = match self {
            Self::Plain { remaining, nulls } => {
                if *remaining == 0 {
                    None
                } else {
                    #[cfg(test)]
                    assert!(*remaining > 0);
                    *remaining -= 1;
                    let bit = (*nulls & 1) != 0;
                    *nulls >>= 1;
                    Some(bit)
                }
            }
            Self::Spans(iter) => iter.next().map(|span| span.is_null()),
        };
        #[cfg(test)]
        assert!(
            if before == 0 {
                result.is_none() && self.len() == 0
            } else {
                result.is_some() && self.len() == before - 1
            },
            "NULL iteration must exhaust or consume exactly one field"
        );
        result
    }

    #[inline]
    fn nth(&mut self, n: usize) -> Option<Self::Item> {
        match self {
            Self::Plain { remaining, nulls } => {
                if n >= *remaining {
                    *remaining = 0;
                    *nulls = 0;
                    None
                } else {
                    *remaining -= n + 1;
                    let shifted = if n < 64 { *nulls >> n } else { 0 };
                    let bit = (shifted & 1) != 0;
                    *nulls = shifted >> 1;
                    Some(bit)
                }
            }
            Self::Spans(iter) => iter.nth(n).map(|span| span.is_null()),
        }
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        let len = match self {
            Self::Plain { remaining, .. } => *remaining,
            Self::Spans(iter) => iter.len(),
        };
        (len, Some(len))
    }
}

impl ExactSizeIterator for ResolvedNullIter<'_> {}

#[derive(Clone)]
enum ResolvedSpanIterRepr {
    Plain { current: *const usize, end: *const usize },
    Spans { current: *const Span, end: *const Span },
}

// Raw cursor pointers keep `ResolvedSpans::fields` and the public
// `Record::iter` `const fn` (since `<[T]>::iter` is not `const`) while keeping
// per-field iteration overhead minimal on the hot path. (Earlier benchmarks
// also showed `split_first` costing 0.7%-2.3% and `slice::Iter` costing
// 0.1%-0.6% on `deserialized_slice`.)
#[derive(Clone)]
pub struct ResolvedSpanIter<'record> {
    input: &'record [u8],
    scratch: &'record [u8],
    repr: ResolvedSpanIterRepr,
    marker: PhantomData<&'record Span>,
    #[cfg(test)]
    remaining_limit: usize,
}

impl fmt::Debug for ResolvedSpanIter<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResolvedSpanIter")
            .field("remaining", &self.len())
            .field("input_len", &self.input.len())
            .field("scratch_len", &self.scratch.len())
            .finish_non_exhaustive()
    }
}

impl<'record> Iterator for ResolvedSpanIter<'record> {
    type Item = &'record [u8];

    // gamma::skip(fn_value.some, reason = "mutation causes non-termination or unbounded resource use")
    #[inline(always)]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "grouped pointer and SIMD operations share a single verified safety precondition"
    )]
    fn next(&mut self) -> Option<Self::Item> {
        match &mut self.repr {
            ResolvedSpanIterRepr::Plain { current, end } => {
                if *current == *end {
                    return None;
                }
                #[cfg(test)]
                assert!(*current < *end, "plain iterator exceeds its endpoint table");
                #[cfg(test)]
                let before = *current;
                // SAFETY: `*current` lies within the validated `plain_ends[1..]` slice,
                // so `current.sub(1)` lies within `plain_ends`.
                unsafe {
                    let start = (*current.sub(1)).wrapping_add(1);
                    let finish = **current;
                    *current = current.add(1);
                    #[cfg(test)]
                    assert!(
                        *current > before && *current <= *end,
                        "plain span iterator must advance within its endpoint table"
                    );
                    Some(self.input.get_unchecked(start..finish))
                }
            }
            ResolvedSpanIterRepr::Spans { current, end } => {
                if *current == *end {
                    // gamma::skip(option.none_to_some, reason = "mutation causes non-termination or unbounded resource use")
                    return None;
                }
                #[cfg(test)]
                assert!(*current < *end, "iterator exceeds its span table");
                #[cfg(test)]
                let before = *current;
                // SAFETY: `current..end` is the original validated span slice, and
                // each successful call advances `current` by exactly one element.
                let span = unsafe {
                    let span = **current;
                    // gamma::skip(assign_value.default, reason = "mutation causes non-termination or unbounded resource use")
                    // gamma::skip(stmt.delete_assign, reason = "mutation causes non-termination or unbounded resource use")
                    // gamma::skip(literal.int_decrement, reason = "mutation causes non-termination or unbounded resource use")
                    *current = current.add(1);
                    #[cfg(test)]
                    assert!(
                        *current > before && *current <= *end,
                        "span iterator must advance within its span table"
                    );
                    span
                };
                Some(resolve_span(self.input, self.scratch, span))
            }
        }
    }

    #[inline]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "grouped pointer and SIMD operations share a single verified safety precondition"
    )]
    fn fold<B, F>(self, mut init: B, mut f: F) -> B
    where
        F: FnMut(B, Self::Item) -> B,
    {
        match self.repr {
            ResolvedSpanIterRepr::Plain { mut current, end } => {
                while current != end {
                    #[cfg(test)]
                    let before = current;
                    #[cfg(test)]
                    assert!(current < end, "plain fold exceeds its endpoint table");
                    // SAFETY: `current` lies within the validated `plain_ends[1..]` slice.
                    let field = unsafe {
                        let start = (*current.sub(1)).wrapping_add(1);
                        let finish = *current;
                        current = current.add(1);
                        #[cfg(test)]
                        assert!(
                            current > before && current <= end,
                            "plain span fold must advance within its endpoint table"
                        );
                        self.input.get_unchecked(start..finish)
                    };
                    init = f(init, field);
                }
            }
            ResolvedSpanIterRepr::Spans { mut current, end } => {
                while current != end {
                    #[cfg(test)]
                    let before = current;
                    #[cfg(test)]
                    assert!(current < end, "span fold exceeds its span table");
                    // SAFETY: `current..end` is the original validated span slice.
                    let span = unsafe {
                        let span = *current;
                        current = current.add(1);
                        #[cfg(test)]
                        assert!(current > before && current <= end, "span fold must advance within its span table");
                        span
                    };
                    init = f(init, resolve_span(self.input, self.scratch, span));
                }
            }
        }
        init
    }

    fn nth(&mut self, n: usize) -> Option<Self::Item> {
        // #[gamma::skip(relational.ge_to_gt, tag = "equivalent", reason = "at equality advancing by the remaining length places current at the same valid one-past end, and next returns None without dereferencing it")]
        if n >= self.len() {
            match &mut self.repr {
                ResolvedSpanIterRepr::Plain { current, end } => *current = *end,
                ResolvedSpanIterRepr::Spans { current, end } => *current = *end,
            }
            return None;
        }
        match &mut self.repr {
            ResolvedSpanIterRepr::Plain { current, .. } => {
                // SAFETY: `n` is below the remaining field count.
                *current = unsafe { current.add(n) };
            }
            ResolvedSpanIterRepr::Spans { current, .. } => {
                // SAFETY: `n` is below the number of spans left in `current..end`.
                *current = unsafe { current.add(n) };
            }
        }
        self.next()
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let remaining = match self.repr {
            ResolvedSpanIterRepr::Plain { current, end } => (end as usize - current as usize) / mem::size_of::<usize>(),
            ResolvedSpanIterRepr::Spans { current, end } => (end as usize - current as usize) / mem::size_of::<Span>(),
        };
        #[cfg(test)]
        assert!(
            remaining <= self.remaining_limit,
            "iterator reservation exceeds its original endpoint table"
        );
        (remaining, Some(remaining))
    }
}

impl ExactSizeIterator for ResolvedSpanIter<'_> {}

impl DoubleEndedIterator for ResolvedSpanIter<'_> {
    #[inline(always)]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "grouped pointer and SIMD operations share a single verified safety precondition"
    )]
    fn next_back(&mut self) -> Option<Self::Item> {
        match &mut self.repr {
            ResolvedSpanIterRepr::Plain { current, end } => {
                if *current == *end {
                    return None;
                }
                // SAFETY: `current < end` lies within `plain_ends[1..]`, so `end.sub(1)`
                // and `end.sub(2)` lie within the validated `plain_ends` slice.
                unsafe {
                    *end = end.sub(1);
                    let finish = **end;
                    let start = (*end.sub(1)).wrapping_add(1);
                    Some(self.input.get_unchecked(start..finish))
                }
            }
            ResolvedSpanIterRepr::Spans { current, end } => {
                if *current == *end {
                    return None;
                }
                // SAFETY: `current..end` is a nonempty part of the original validated
                // span slice, so the element before `end` is still in that slice.
                *end = unsafe { end.sub(1) };
                // SAFETY: `end` now addresses an element of the original span slice
                // that neither end of the iterator has yielded yet.
                let span = unsafe { **end };
                Some(resolve_span(self.input, self.scratch, span))
            }
        }
    }
}

#[expect(
    clippy::non_send_fields_in_send_ty,
    reason = "ResolvedSpanIterRepr holds read-only pointers into `'record` slices"
)]
// SAFETY: `ResolvedSpans::fields` derives `ResolvedSpanIterRepr`'s cursor
// pointers exclusively from immutable `'record`-borrowed backing slices:
// `&'record [usize]` for `Plain` (reading `*current` and the preceding
// sentinel/endpoint `*current.sub(1)`) or `&'record [Span]` for `Spans`.
// Moving the iterator across threads does not relocate or mutate either
// backing slice and preserves cursor bounds for `'record`.
unsafe impl Send for ResolvedSpanIter<'_> {}
// SAFETY: shared access to the iterator never advances its private pointer,
// and every referenced component is immutable.
unsafe impl Sync for ResolvedSpanIter<'_> {}

#[inline(always)]
#[expect(clippy::inline_always, reason = "validated record views must retain zero-cost field resolution")]
fn resolve_span<'record>(input: &'record [u8], scratch: &'record [u8], span: Span) -> &'record [u8] {
    let source = match span.source() {
        Source::Input => input,
        Source::Scratch => scratch,
    };
    let start = span.start();
    let end = span.end();
    // Checked slicing here measured 30.7% more instructions on matrix
    // record_slice/wide (1,480,465 to 1,934,346 Ir) and 10.9% more on metrics
    // (2,676,124 to 2,966,931 Ir), so the slicing stays unchecked.
    // SAFETY: the owning span collection checked each source bound while
    // constructing the span and revalidated the external input once when
    // constructing this view.
    unsafe { source.get_unchecked(start..end) }
}

#[cfg(test)]
mod focused_tests;

#[cfg(test)]
mod tests {
    use alloc::vec::Vec;
    use core::ops::Range;
    use std::panic::{AssertUnwindSafe, catch_unwind};

    use super::{Source, Span, SpanSet, SpanStorage};

    #[test]
    fn mark_input_nulls_rebuilds_bounds_when_marking_a_matching_span() {
        let input = b"alpha,\\N";
        let mut spans = SpanSet::from([
            Span::new(Source::Input, 0..5, false).expect("alpha span"),
            Span::new(Source::Input, 6..8, false).expect("null span"),
        ]);
        assert_eq!(spans.input_end(), 8);
        spans.mark_input_nulls(input, |_| false);
        assert_eq!(spans.input_end(), 8);
        spans.mark_input_nulls(input, |field| field == b"\\N");
        assert_eq!(spans.input_end(), 6);
        assert!(spans.spans[1].is_null());
    }

    #[test]
    fn buffer_bound_guards_reject_mutation_before_visiting_fields() {
        let input = b" a ";
        let scratch = b" b ";
        let original = SpanSet::from([
            Span::new(Source::Input, 0..3, false).expect("bounded input span"),
            Span::new(Source::Scratch, 0..3, false).expect("bounded scratch span"),
        ]);
        for (input_len, scratch_len) in [(2, 3), (3, 2), (3, 3)] {
            let mut spans = original.clone();
            let mut visited = false;
            let result = catch_unwind(AssertUnwindSafe(|| {
                spans.trim_ascii_where(&input[..input_len], &scratch[..scratch_len], |_| {
                    visited = true;
                    true
                });
            }));
            if input_len == 3 && scratch_len == 3 {
                result.expect("valid span operation");
                assert!(visited);
                let resolved = spans.resolved(input, scratch);
                assert_eq!(resolved.get(0), Some(b"a".as_slice()));
                assert_eq!(resolved.get(1), Some(b"b".as_slice()));
            } else {
                assert!(result.is_err());
                assert!(!visited);
                assert_eq!(spans, original);
            }
        }
        for input_len in [2, 3] {
            let mut spans = original.clone();
            let mut visited = false;
            let result = catch_unwind(AssertUnwindSafe(|| {
                spans.mark_input_nulls(&input[..input_len], |_| {
                    visited = true;
                    true
                });
            }));
            if input_len == 3 {
                result.expect("valid NULL marking");
                assert!(visited);
                assert!(spans.spans[0].is_null());
                assert!(!spans.spans[1].is_null());
                let resolved = spans.resolved(input, scratch);
                assert_eq!(resolved.get(0), Some(b"".as_slice()));
                assert_eq!(resolved.get(1), Some(b" b ".as_slice()));
            } else {
                assert!(result.is_err());
                assert!(!visited);
                assert_eq!(spans, original);
            }
        }

        for (invalid, mark_null) in [(false, false), (false, true), (true, true)] {
            for operation in 0..3 {
                let mut storage = SpanStorage::with_capacity(2);
                assert!(storage.begin(input, Span::MAX_OFFSET));
                assert!(storage.try_push_input_bounded(0..3, false, 2, 3));
                assert!(storage.try_push_input_bounded(0..3, true, 2, 3));
                let mut visited = false;
                let input_len = if invalid { 2 } else { 3 };
                let result = catch_unwind(AssertUnwindSafe(|| match operation {
                    0 => storage.trim_ascii_where(&input[..input_len], |_| {
                        visited = true;
                        true
                    }),
                    1 => storage.mark_input_nulls(&input[..input_len], |_| {
                        visited = true;
                        mark_null
                    }),
                    _ => storage.push_null(if invalid { 4 } else { 3 }),
                }));
                if invalid {
                    assert!(result.is_err());
                    assert!(!visited);
                    assert_eq!(storage.spans.len(), 2);
                    assert_eq!(storage.spans[0].range(), 0..3);
                } else {
                    result.expect("valid span mutation");
                    assert_eq!(visited, operation != 2);
                    match operation {
                        0 => assert_eq!(storage.resolved(input).get(0), Some(b"a".as_slice())),
                        1 => {
                            assert_eq!(storage.spans[0].is_null(), mark_null);
                            assert!(!storage.spans[1].is_null());
                        }
                        _ => {
                            assert_eq!(storage.spans.len(), 3);
                            assert!(storage.spans[2].is_null());
                            assert_eq!(storage.spans[2].range(), 3..3);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn span_flags_do_not_consume_offset_bits() {
        // The top two bits of `Span::start` are reserved for the source and
        // NULL flags; every value up to `MAX_OFFSET` must round-trip
        // exactly through a real `start`/`end` pair.
        let start = Span::MAX_OFFSET - 1;
        let span = Span::new(Source::Scratch, start..start + 1, true).expect("valid slice offsets fit below the two reserved top bits");
        assert_eq!(span.source(), Source::Scratch);
        assert_eq!(span.start()..span.end(), start..start + 1);
        assert!(span.is_quoted());
        assert!(!span.is_null());
    }

    #[test]
    fn span_rejects_offsets_that_collide_with_flags() {
        assert!(Span::new(Source::Input, Span::MAX_OFFSET + 1..usize::MAX, false).is_none());
    }

    #[test]
    fn from_valid_range_round_trips_at_the_max_offset_boundary() {
        // `push_span` builds spans through `from_valid_range`, never `new`, so
        // the packing must be pinned directly against the constructor the
        // parser actually calls. `MAX_OFFSET` is the largest offset that does
        // not alias `FLAG` or `NULL_FLAG`; anything wrong in the packing
        // arithmetic would corrupt exactly this boundary value.
        let mut spans = SpanSet::new();
        spans.push(Source::Scratch, Span::MAX_OFFSET - 1..Span::MAX_OFFSET, true);
        let span = *spans.get(0).expect("one span");
        assert_eq!(span.source(), Source::Scratch);
        assert_eq!(span.start()..span.end(), Span::MAX_OFFSET - 1..Span::MAX_OFFSET);
        assert!(span.is_quoted());
        assert!(!span.is_null());
    }

    /// Offsets past 4 GiB must pack exactly on 64-bit targets, where the
    /// documented limit is beyond any possible allocation. No buffer is
    /// needed, because spans hold offsets only.
    #[cfg(target_pointer_width = "64")]
    #[test]
    fn spans_pack_offsets_above_four_gib() {
        let offset = 1_usize << 40;
        let span = Span::new(Source::Input, offset..offset + 3, false).expect("a 1 TiB offset fits a 64-bit span");
        assert_eq!(span.source(), Source::Input);
        assert_eq!(span.range(), offset..offset + 3);
        assert!(!span.is_quoted());
        assert!(!span.is_null());

        let mut spans = SpanSet::new();
        spans.push(Source::Input, offset..offset + 3, false);
        assert_eq!(spans.get(0), Some(&span));
        assert_eq!(spans.input_end(), offset + 3);

        let null = Span::from_valid_null(Source::Input, offset);
        assert_eq!(null.source(), Source::Input);
        assert!(null.is_null());
        assert_eq!(null.range(), offset..offset);
    }

    #[test]
    fn storage_binds_spans_to_checked_input_and_owned_scratch() {
        let input = b"abc";
        let mut storage = SpanStorage::with_capacity(2);
        assert!(storage.begin(input, input.len()));
        assert!(storage.try_push_input_bounded(0..2, false, 2, 2));
        storage.scratch_extend_from_slice(b"c");
        assert!(storage.try_push_scratch_bounded(0..1, true, 2, 2));

        let resolved = storage.resolved(input);
        assert_eq!(resolved.get(0), Some(b"ab".as_slice()));
        assert_eq!(resolved.get(1), Some(b"c".as_slice()));
        assert_eq!(storage.get(b"a", 0), None);
        assert_eq!(storage.get(b"", 1), Some(b"c".as_slice()));
        assert_eq!(storage.get(b"abc", 999), None);
    }

    #[test]
    fn storage_rejects_ranges_outside_the_bound_record() {
        let mut storage = SpanStorage::with_capacity(1);
        assert!(storage.begin(b"abc", 3));
        assert!(!storage.try_push_input_bounded(2..4, false, 1, 4));
        storage.scratch_extend_from_slice(b"abcd");
        assert!(!storage.try_push_scratch_bounded(0..4, false, 1, 4));
    }

    #[test]
    fn storage_respects_a_shrunken_packed_offset_limit() {
        let mut storage = SpanStorage::with_capacity(1);
        assert!(!storage.begin(b"abc", 2));
        assert!(storage.begin(b"ab", 2));
    }

    #[test]
    #[should_panic(expected = "span range 2..1 is inverted")]
    fn an_inverted_range_panic_names_the_range() {
        _ = Span::from_valid_range(Source::Input, Range { start: 2, end: 1 }, false);
    }

    #[test]
    #[should_panic(expected = "span storage does not fit the input buffer")]
    fn storage_refuses_to_resolve_against_a_shorter_input() {
        let mut storage = SpanStorage::with_capacity(1);
        assert!(storage.begin(b"abc", 3));
        assert!(storage.try_push_input_bounded(0..3, false, 1, 3));
        _ = storage.resolved(b"ab");
    }

    #[test]
    fn span_set_reserves_and_shrinks_capacity() {
        let mut set = SpanSet::default();
        assert!(set.is_empty());
        assert_eq!(set.len(), 0);
        set.reserve(10);
        assert!(set.capacity() >= 10);
        set.shrink_to(2);
        assert!(set.capacity() >= 2);
    }

    #[test]
    #[expect(clippy::reversed_empty_ranges, reason = "deliberately testing inverted range rejection")]
    fn span_set_bounded_push_and_iteration() {
        let mut set = SpanSet::default();
        set.push(Source::Input, 0..3, false);
        set.push_null(Source::Scratch, 3);
        assert_eq!(set.len(), 2);
        assert!(!set.is_empty());

        assert!(!set.try_push_bounded(Source::Input, 5..2, false, 10, 10)); // inverted
        assert!(!set.try_push_bounded(Source::Input, 0..3, false, 2, 10)); // max_fields
        assert!(!set.try_push_bounded(Source::Input, 0..20, false, 10, 5)); // max_field_bytes
        assert!(!set.try_push_bounded(Source::Input, 0..Span::MAX_OFFSET + 1, false, 10, usize::MAX)); // max offset
        assert!(set.try_push_bounded(Source::Input, 3..6, true, 10, 10));

        let mut count = 0;
        for s in &set {
            count += 1;
            assert!(s.end() >= s.start());
        }
        assert_eq!(count, 3);
    }

    #[test]
    fn span_set_resolved_lookup_and_lifecycle() {
        let mut set = SpanSet::default();
        set.push(Source::Input, 0..3, false);
        set.push_null(Source::Scratch, 3);
        assert!(set.try_push_bounded(Source::Input, 3..6, true, 10, 10));

        let input = b"abc   def";
        let scratch = b"123456";
        _ = set.resolved(input, scratch);
        set.push(Source::Input, 6..9, false);
        set.push(Source::Scratch, 0..3, false);
        set.trim_ascii_where(input, scratch, |_| true);
        set.trim_ascii_where(input, scratch, |quoted| !quoted);
        set.mark_input_nulls(input, |b| b == b"abc");

        let resolved = set.resolved(input, scratch);
        assert_eq!(resolved.len(), 5);
        assert!(!resolved.is_empty());
        assert_eq!(resolved.get(0), Some(b"".as_slice()));
        assert_eq!(resolved.is_null(0), Some(true));
        assert!(resolved.field_is_null(0));
        assert_eq!(resolved.source(0), Some(Source::Input));
        assert_eq!(resolved.get_entry(0), Some((b"".as_slice(), true)));

        // Out of bounds access on resolved spans
        assert_eq!(resolved.get(999), None);
        assert_eq!(resolved.get_entry(999), None);
        assert_eq!(resolved.is_null(999), None);
        assert_eq!(resolved.source(999), None);

        let mut fields_iter = resolved.fields();
        let (hint_min, hint_max) = fields_iter.size_hint();
        assert_eq!(hint_min, 5);
        assert_eq!(hint_max, Some(5));
        assert!(fields_iter.next().is_some());

        assert_eq!(resolved.span_iter().count(), 5);
        assert_eq!(resolved.nulls().count(), 5);

        set.truncate(1);
        assert_eq!(set.len(), 1);
        set.clear();
        assert_eq!(set.len(), 0);
    }

    #[test]
    fn span_set_converts_from_array_and_vec() {
        let arr = [Span::from_valid_range(Source::Input, 0..1, false)];
        let from_arr = SpanSet::from(arr);
        assert_eq!(from_arr.len(), 1);

        let v = alloc::vec![Span::from_valid_range(Source::Input, 0..1, false)];
        let from_vec = SpanSet::from(v);
        assert_eq!(from_vec.len(), 1);
    }

    #[test]
    #[expect(clippy::reversed_empty_ranges, reason = "deliberately testing inverted range rejection")]
    fn span_storage_comprehensive_methods() {
        let mut storage = SpanStorage::with_capacity(4);
        assert_eq!(storage.len(), 0);
        assert!(storage.capacity() >= 4);
        storage.reserve(10);
        storage.shrink_to(2);
        storage.shrink_scratch_to(0);
        assert_eq!(storage.scratch_capacity(), 0);
        assert_eq!(storage.scratch_len(), 0);

        storage.scratch_push(b'x');
        assert_eq!(storage.scratch_len(), 1);
        assert!(!storage.try_push_scratch_bounded(0..1, false, 0, 10)); // max_fields reached

        let input = b"  hello  world  ";
        assert!(storage.begin(input, input.len()));
        assert!(!storage.try_push_input_bounded(5..2, false, 10, 10)); // inverted
        assert!(storage.try_push_input_bounded(0..9, false, 5, 20));
        assert!(storage.try_push_input_bounded(9..16, true, 5, 20));
        storage.push_null(16);

        assert!(!storage.try_push_scratch_bounded(5..2, false, 10, 10)); // inverted
        assert!(!storage.try_push_scratch_bounded(0..1, false, 3, 10)); // max_fields
        assert!(!storage.try_push_scratch_bounded(0..10, false, 10, 5)); // max_field_bytes
        assert!(!storage.try_push_scratch_bounded(0..10, false, 10, 20)); // scratch len exceeded
        assert!(!storage.try_push_scratch_bounded(0..1, false, 10, 20)); // input len check

        storage.scratch_extend_from_slice(b"world");
        assert!(storage.try_push_scratch_bounded(0..5, true, 10, 20));
        assert!(storage.try_push_scratch_bounded(0..5, false, 10, 20));

        storage.trim_ascii_where(input, |quoted| !quoted);
        storage.trim_ascii_where(input, |_| true);
        storage.mark_input_nulls(input, |b| b == b"hello");

        assert_eq!(storage.iter().count(), 5);
        let mut iter = storage.resolved(input).fields();
        while iter.next().is_some() {}
        assert!(iter.next().is_none());

        assert_eq!(storage.get(input, 0), Some(b"".as_slice()));
        assert_eq!(storage.get(input, 1), Some(b"world".as_slice()));
        assert_eq!(storage.get(b"short", 1), None);

        storage.clear_spans();
        assert_eq!(storage.len(), 0);

        storage.clear();
        assert_eq!(storage.len(), 0);
        assert_eq!(storage.scratch_len(), 0);
    }

    #[test]
    fn resolved_span_iter_nth_jumps_and_then_exhausts() {
        let input = b"a,bb,ccc,dddd";
        let mut storage = SpanStorage::with_capacity(4);
        assert!(storage.begin(input, input.len()));
        for range in [0..1, 2..4, 5..8, 9..13] {
            assert!(storage.try_push_input_bounded(range, false, 10, 20));
        }
        let resolved = storage.resolved(input);

        let mut fields = resolved.fields();
        let jumps: [(usize, Option<&[u8]>, usize); 3] = [(0, Some(b"a"), 3), (1, Some(b"ccc"), 1), (1, None, 0)];
        for (n, expected, remaining) in jumps {
            assert_eq!(fields.nth(n), expected, "nth({n})");
            assert_eq!(fields.len(), remaining, "after nth({n})");
        }
        assert_eq!(fields.next(), None);

        let mut fields = resolved.fields();
        assert_eq!(fields.nth(3), Some(b"dddd".as_slice()));
        assert_eq!(fields.next(), None);
        assert_eq!(resolved.fields().nth(usize::MAX), None);
    }

    #[test]
    fn resolved_span_iter_meets_in_the_middle_from_both_ends() {
        let input = b"a,bb,ccc,dddd";
        let mut storage = SpanStorage::with_capacity(4);
        assert!(storage.begin(input, input.len()));
        storage.scratch_extend_from_slice(b"xyz");
        assert!(storage.try_push_input_bounded(0..1, false, 10, 20));
        assert!(storage.try_push_scratch_bounded(0..3, false, 10, 20));
        assert!(storage.try_push_input_bounded(5..8, false, 10, 20));
        assert!(storage.try_push_input_bounded(9..13, false, 10, 20));
        let resolved = storage.resolved(input);

        let mut fields = resolved.fields();
        assert_eq!(fields.next_back(), Some(b"dddd".as_slice()));
        assert_eq!(fields.len(), 3);
        assert_eq!(fields.next(), Some(b"a".as_slice()));
        assert_eq!(fields.len(), 2);
        assert_eq!(fields.next_back(), Some(b"ccc".as_slice()));
        assert_eq!(fields.len(), 1);
        assert_eq!(fields.next_back(), Some(b"xyz".as_slice()));
        assert_eq!(fields.len(), 0);
        assert_eq!(fields.next_back(), None);
        assert_eq!(fields.next(), None);

        let mut fields = resolved.fields();
        assert_eq!(fields.next_back(), Some(b"dddd".as_slice()));
        assert_eq!(fields.nth(2), Some(b"ccc".as_slice()));
        assert_eq!(fields.next_back(), None);
        assert_eq!(
            resolved.fields().rev().collect::<Vec<_>>(),
            [b"dddd".as_slice(), b"ccc", b"xyz", b"a"]
        );
    }

    #[test]
    #[expect(clippy::reversed_empty_ranges, reason = "reversed ranges check that invalid spans are rejected")]
    fn span_constructor_boundaries_are_exact() {
        assert!(Span::offset_fits(Span::MAX_OFFSET));
        assert!(!Span::offset_fits(Span::MAX_OFFSET + 1));
        assert_eq!(Span::bounded_offset(3), 3);
        assert_eq!(Span::bounded_offset(Span::MAX_OFFSET), Span::MAX_OFFSET);
        assert_eq!(Span::bounded_offset(Span::MAX_OFFSET + 1), Span::MAX_OFFSET);
        assert_eq!(
            Span::new(Source::Input, Span::MAX_OFFSET..Span::MAX_OFFSET, false)
                .expect("the maximum packed offset is valid")
                .range(),
            Span::MAX_OFFSET..Span::MAX_OFFSET
        );
        assert!(Span::new(Source::Input, 2..1, false).is_none());
        assert!(Span::new(Source::Input, Span::MAX_OFFSET + 1..Span::MAX_OFFSET + 1, false).is_none());
        assert!(Span::new(Source::Input, 0..Span::MAX_OFFSET + 1, false).is_none());

        let mut null = Span::from_valid_null(Source::Scratch, Span::MAX_OFFSET);
        null.trim_ascii(&[], &[]);
        assert_eq!(null.source(), Source::Scratch);
        assert_eq!(null.range(), Span::MAX_OFFSET..Span::MAX_OFFSET);
        assert!(null.is_null());

        catch_unwind(|| Span::from_valid_range(Source::Input, 2..1, false)).unwrap_err();
        catch_unwind(|| Span::from_valid_range(Source::Input, Span::MAX_OFFSET..Span::MAX_OFFSET + 1, false)).unwrap_err();
    }

    #[test]
    fn span_set_bounds_follow_every_mutation() {
        let mut set = SpanSet::with_capacity(4);
        assert!(set.capacity() >= 4);
        set.reserve(128);
        let reserved_capacity = set.capacity();
        assert!(reserved_capacity >= 128);
        set.shrink_to(4);
        assert!(set.capacity() <= reserved_capacity);
        assert!(set.capacity() >= 4);
        set.push(Source::Input, 5..9, false);
        set.push(Source::Scratch, 2..7, true);
        set.push_null(Source::Scratch, 10);
        assert_eq!((set.input_end(), set.scratch_end()), (9, 10));

        set.truncate(2);
        assert_eq!((set.input_end(), set.scratch_end()), (9, 7));
        set.truncate(1);
        assert_eq!((set.input_end(), set.scratch_end()), (9, 0));

        set.push(Source::Input, 0..12, false);
        set.push(Source::Scratch, 0..11, false);
        set.truncate(1);
        assert_eq!((set.input_end(), set.scratch_end()), (9, 0));

        set.push(Source::Scratch, 0..6, false);
        set.clear();
        assert_eq!((set.input_end(), set.scratch_end()), (0, 0));

        let from_array = SpanSet::from([
            Span::from_valid_range(Source::Scratch, 3..8, false),
            Span::from_valid_range(Source::Input, 1..4, false),
        ]);
        assert_eq!((from_array.input_end(), from_array.scratch_end()), (4, 8));

        let from_vec = SpanSet::from(alloc::vec![
            Span::from_valid_range(Source::Input, 0..2, false),
            Span::from_valid_null(Source::Scratch, 6),
        ]);
        assert_eq!((from_vec.input_end(), from_vec.scratch_end()), (2, 6));
    }

    #[test]
    #[expect(clippy::reversed_empty_ranges, reason = "reversed ranges check that invalid spans are rejected")]
    fn span_set_bounded_push_accepts_exact_limits_and_rejects_each_violation() {
        let mut set = SpanSet::new();
        assert!(set.try_push_bounded(Source::Input, 0..3, false, 1, 3));
        assert_eq!(set.get(0).expect("one field").range(), 0..3);
        assert!(!set.try_push_bounded(Source::Input, 3..3, false, 1, 0));

        set.clear();
        assert!(!set.try_push_bounded(Source::Input, 4..3, false, 2, 10));
        assert!(!set.try_push_bounded(Source::Input, 0..4, false, 2, 3));
        assert_eq!((set.input_end(), set.scratch_end()), (0, 0));
        assert!(set.try_push_bounded(Source::Input, Span::MAX_OFFSET..Span::MAX_OFFSET, true, 2, 0,));
        let span = set.get(0).expect("maximum endpoint is accepted");
        assert_eq!(span.range(), Span::MAX_OFFSET..Span::MAX_OFFSET);
        assert!(span.is_quoted());
        assert_eq!(set.input_end(), Span::MAX_OFFSET);
    }

    #[test]
    fn span_set_trim_and_null_marking_preserve_sources_and_flags() {
        let input = b"nilnil  a   ";
        let scratch = b"nil";
        let mut set = SpanSet::new();
        set.push(Source::Input, 0..3, false);
        set.push(Source::Input, 3..6, true);
        set.push(Source::Scratch, 0..3, false);
        set.push(Source::Input, 6..12, false);
        set.push(Source::Input, 6..12, true);

        set.mark_input_nulls(input, |field| field == b"nil");
        let resolved = set.resolved(input, scratch);
        assert_eq!(resolved.nulls().collect::<Vec<_>>(), [true, false, false, false, false]);
        assert_eq!(resolved.get(1), Some(b"nil".as_slice()));
        assert_eq!(resolved.get(2), Some(b"nil".as_slice()));

        set.trim_ascii_where(input, scratch, |quoted| !quoted);
        assert_eq!((set.input_end(), set.scratch_end()), (12, 3));
        let resolved = set.resolved(input, scratch);
        assert_eq!(resolved.get(3), Some(b"a".as_slice()));
        assert_eq!(resolved.get(4), Some(b"  a   ".as_slice()));
        assert_eq!(resolved.get(1), Some(b"nil".as_slice()));
        assert_eq!(resolved.is_null(1), Some(false));
        assert_eq!(resolved.is_null(0), Some(true));
        assert!(!resolved.field_is_null(1));
        assert!(resolved.field_is_null(0));
        assert!(!resolved.field_is_null(999));

        let mut trimmed_bounds = SpanSet::new();
        trimmed_bounds.push(Source::Input, 0..4, false);
        trimmed_bounds.trim_ascii_where(b"a   ", b"", |_| true);
        assert_eq!(trimmed_bounds.input_end(), 1);
        assert_eq!(trimmed_bounds.resolved(b"a", b"").get(0), Some(b"a".as_slice()));
    }

    #[test]
    fn span_storage_enforces_input_scratch_and_capacity_invariants() {
        let mut storage = SpanStorage::with_capacity(3);
        assert!(storage.capacity() >= 3);
        assert!(storage.accepts_input(b""));
        assert!(!storage.accepts_input(b"x"));

        assert!(storage.begin(b"abcd", 4));
        assert!(!storage.try_push_input_bounded(0..4, false, 2, 3));
        assert!(storage.try_push_input_bounded(0..4, false, 1, 4));
        assert_eq!(storage.get(b"abcd", 0), Some(b"abcd".as_slice()));
        assert!(!storage.try_push_input_bounded(0..0, false, 1, 0));
        storage.scratch_extend_from_slice(b"wxyz");
        assert!(!storage.try_push_scratch_bounded(0..4, false, 1, 4));

        storage.clear_spans();
        assert!(storage.try_push_scratch_bounded(0..4, true, 1, 4));
        assert_eq!(storage.get(b"", 0), Some(b"wxyz".as_slice()));

        assert!(storage.begin(b"ab", 2));
        storage.scratch_extend_from_slice(b"xyz");
        assert!(!storage.try_push_scratch_bounded(0..2, false, 2, 1));
        assert!(!storage.try_push_scratch_bounded(0..3, false, 1, 3));
        assert!(storage.try_push_scratch_bounded(0..2, false, 1, 2));
        assert_eq!(storage.iter().next().expect("one span").range(), 0..2);

        storage.clear_spans();
        storage.push_null(2);
        assert_eq!(storage.iter().next().expect("one NULL").range(), 2..2);

        storage.reserve(100);
        let old_capacity = storage.capacity();
        assert!(old_capacity >= storage.len() + 100);
        storage.shrink_to(2);
        assert!(storage.capacity() <= old_capacity);
        assert!(storage.capacity() >= storage.len().max(2));

        storage.scratch_extend_from_slice(&[b'x'; 100]);
        let (_, scratch) = storage.parts_mut();
        scratch.reserve(1000);
        let old_scratch_capacity = storage.scratch_capacity();
        assert!(old_scratch_capacity >= storage.scratch_len() + 1000);
        storage.shrink_scratch_to(3);
        assert!(storage.scratch_capacity() <= old_scratch_capacity);
        assert!(storage.scratch_capacity() >= storage.scratch_len());

        storage.clear();
        assert_eq!((storage.len(), storage.scratch_len()), (0, 0));
        assert!(storage.accepts_input(b""));
        assert!(!storage.accepts_input(b"x"));
    }

    #[test]
    fn span_storage_trim_and_null_predicates_select_only_intended_fields() {
        let input = b"nil  a    b  ";
        let mut storage = SpanStorage::with_capacity(4);
        assert!(storage.begin(input, input.len()));
        assert!(storage.try_push_input_bounded(0..3, false, 4, 10));
        assert!(storage.try_push_input_bounded(3..8, false, 4, 10));
        assert!(storage.try_push_input_bounded(8..13, true, 4, 10));
        storage.scratch_extend_from_slice(b"nil");
        assert!(storage.try_push_scratch_bounded(0..3, false, 4, 10));

        storage.mark_input_nulls(input, |field| field == b"nil");
        let spans: Vec<_> = storage.iter().collect();
        assert!(spans[0].is_null());
        assert!(!spans[1].is_null());
        assert!(!spans[2].is_null());
        assert!(!spans[3].is_null());

        storage.trim_ascii_where(input, |quoted| !quoted);
        let resolved = storage.resolved(input);
        assert_eq!(resolved.get(1), Some(b"a".as_slice()));
        assert_eq!(resolved.get(2), Some(b"  b  ".as_slice()));
        assert_eq!(resolved.get(3), Some(b"nil".as_slice()));
    }

    #[test]
    fn trim_and_storage_boundaries_are_observable() {
        let mut one_space = Span::from_valid_range(Source::Input, 0..1, false);
        one_space.trim_ascii(b" ", b"");
        assert_eq!(one_space.range(), 1..1);

        let mut reserve = SpanStorage::with_capacity(0);
        assert_eq!(reserve.capacity(), 0);
        reserve.reserve(64);
        assert!(reserve.capacity() >= 64);

        reserve.scratch_push(b'x');
        let (_, scratch) = reserve.parts_mut();
        assert_eq!(scratch.as_slice(), b"x");

        let mut entries = SpanSet::new();
        entries.push(Source::Input, 0..1, false);
        entries.push_null(Source::Input, 1);
        let resolved = entries.resolved(b"x", b"");
        assert_eq!(resolved.get_entry(0), Some((b"x".as_slice(), false)));
        assert_eq!(resolved.get_entry(1), Some((b"".as_slice(), true)));

        let mut scratch_bounds = SpanSet::new();
        scratch_bounds.push(Source::Scratch, 0..2, false);
        scratch_bounds.push(Source::Scratch, 0..7, false);
        scratch_bounds.trim_ascii_where(b"", b"1234567", |_| false);
        assert_eq!(scratch_bounds.scratch_end(), 7);
    }

    #[test]
    fn from_vec_moves_buffer_directly_and_computes_exact_bounds() {
        let empty = SpanSet::from(Vec::new());
        assert!(empty.is_empty());
        assert_eq!((empty.input_end(), empty.scratch_end()), (0, 0));

        let single_vec = alloc::vec![Span::from_valid_range(Source::Input, 2..5, false)];
        let single_ptr = single_vec.as_ptr();
        let single = SpanSet::from(single_vec);
        assert_eq!(single.spans.as_ptr(), single_ptr);
        assert_eq!((single.input_end(), single.scratch_end()), (5, 0));

        let spans = alloc::vec![
            Span::from_valid_range(Source::Input, 4..10, false),
            Span::from_valid_range(Source::Scratch, 1..9, true),
            Span::from_valid_range(Source::Input, 0..3, false),
            Span::from_valid_range(Source::Scratch, 0..4, false),
        ];
        let ptr = spans.as_ptr();
        let set = SpanSet::from(spans);
        assert_eq!(set.spans.as_ptr(), ptr);
        assert_eq!(set.len(), 4);
        assert_eq!((set.input_end(), set.scratch_end()), (10, 9));
        let resolved = set.resolved(b"0123456789", b"abcdefghi");
        assert_eq!(resolved.get(0), Some(b"456789".as_slice()));
        assert_eq!(resolved.get(1), Some(b"bcdefghi".as_slice()));
        assert_eq!(resolved.get(2), Some(b"012".as_slice()));
        assert_eq!(resolved.get(3), Some(b"abcd".as_slice()));
    }
}
