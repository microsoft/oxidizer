// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use alloc::boxed::Box;
use core::ops::Range;
use core::{fmt, mem, str};

use super::{FieldIter, FieldOffsetOverflow, RecordFieldsRef, RecordStorage};
use crate::bytes::{is_ascii, is_valid_utf8_non_ascii};

#[cfg(test)]
mod focused_tests;

#[derive(Clone, Copy, Debug)]
pub struct Utf8FieldsRef<'a> {
    fields: RecordFieldsRef<'a>,
}

impl<'a> Utf8FieldsRef<'a> {
    #[inline(always)]
    #[must_use]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    pub fn get(&self, index: usize) -> Option<&'a str> {
        let bytes = self.fields.get(index)?;
        // SAFETY: every field in `Utf8RecordStorage` is validated UTF-8.
        Some(unsafe { str::from_utf8_unchecked(bytes) })
    }
}

/// Refill callback for [`Utf8RecordStorage::try_refill_checked_with`].
///
/// Using a trait method instead of `FnOnce::call_once` allows callers to
/// attach `#[inline(always)]` to the refill implementation itself.
pub trait CheckedRefill<Ctx, T> {
    /// Refills `storage` using `ctx`, returning `Some(token)` on success.
    fn refill(self, ctx: Ctx, storage: &mut RecordStorage) -> Option<T>;
}

#[derive(Clone, Default, Eq, PartialEq, Hash)]
pub struct Utf8RecordStorage {
    storage: RecordStorage,
}

const MAX_DEBUG_FIELDS: usize = 16;
const MAX_DEBUG_FIELD_BYTES: usize = 64;

struct BoundedDebugStr<'a>(&'a str);

impl fmt::Debug for BoundedDebugStr<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.0.len() <= MAX_DEBUG_FIELD_BYTES {
            fmt::Debug::fmt(self.0, f)
        } else {
            let cutoff = self.0.floor_char_boundary(MAX_DEBUG_FIELD_BYTES);
            write!(f, "{:?}... ({} bytes)", &self.0[..cutoff], self.0.len())
        }
    }
}

impl fmt::Debug for Utf8RecordStorage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut list = f.debug_list();
        for field in self.iter().take(MAX_DEBUG_FIELDS) {
            list.entry(&BoundedDebugStr(field));
        }
        if self.len() > MAX_DEBUG_FIELDS {
            list.finish_non_exhaustive()
        } else {
            list.finish()
        }
    }
}

/// Error produced when [`RecordStorage`] bytes or field boundaries fail UTF-8 validation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Utf8RecordError {
    /// Malformed UTF-8 detected in a committed field or in trailing bytes past the last field.
    ///
    /// - When a committed field contains invalid UTF-8 or splits a code point,
    ///   `index` is that field's zero-based index (`0..storage.len()`) and
    ///   `error` offsets are relative to that field slice.
    /// - When every committed field is valid UTF-8 but trailing bytes remain in
    ///   the buffer after the last field end, `index` equals the sentinel
    ///   `storage.len()` and `error` offsets are relative to `storage.bytes()`.
    InvalidField { index: usize, error: str::Utf8Error },
}

struct Utf8RefillRollback<'storage> {
    storage: &'storage mut RecordStorage,
}

impl Drop for Utf8RefillRollback<'_> {
    fn drop(&mut self) {
        self.storage.clear();
    }
}

#[cold]
#[inline(never)]
fn find_invalid_utf8_field(storage: &RecordStorage) -> Utf8RecordError {
    let bytes = storage.bytes();
    match str::from_utf8(bytes) {
        Err(error) => {
            let Some((index, field)) = storage.iter().enumerate().find(|(_, field)| str::from_utf8(field).is_err()) else {
                return Utf8RecordError::InvalidField {
                    index: storage.len(),
                    error,
                };
            };
            let error = str::from_utf8(field).expect_err("the selected field contains an invalid sequence");
            Utf8RecordError::InvalidField { index, error }
        }
        Ok(text) => {
            let (index, (field, _)) = storage
                .iter()
                .zip(storage.ends())
                .enumerate()
                .find(|entry| !text.is_char_boundary(*entry.1.1))
                .expect("a non-boundary field end must exist");
            let error = str::from_utf8(field).expect_err("a field ending within a code point must be invalid");
            Utf8RecordError::InvalidField { index, error }
        }
    }
}

#[cfg_attr(
    all(target_arch = "x86_64", target_feature = "sse2"),
    expect(clippy::cast_ptr_alignment, reason = "unaligned SSE2 loads accept arbitrary byte pointers")
)]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
fn is_ascii_inline_64(bytes: &[u8]) -> bool {
    const HIGH_BITS: u64 = 0x8080_8080_8080_8080;
    let len = bytes.len();
    if len > 64 {
        return false;
    }
    let ptr = bytes.as_ptr();
    // SAFETY: `bytes` is readable over `0..len` and every fixed-width load is
    // guarded by a minimum length matching its width:
    // - SSE2 (`target_feature = "sse2"`): `len >= 16` permits unaligned 16-byte
    //   loads at `0..16` and `(len - 16)..len`; `len > 32` additionally permits
    //   `16..32` and `(len - 32)..(len - 16)`. `_mm_loadu_si128` accepts any
    //   byte alignment.
    // - Scalar: `len >= 8` permits unaligned 8-byte loads at `0..8` and
    //   `(len - 8)..len`; `len >= 4` permits unaligned 4-byte loads at `0..4`
    //   and `(len - 4)..len`; `len >= 2` permits an unaligned 2-byte load at
    //   `0..2` and a 1-byte read at `len - 1`; the final `*ptr` dereference is
    //   short-circuited when `len == 0` so `len == 1`.
    unsafe {
        #[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
        if len >= 16 {
            use core::arch::x86_64::{__m128i, _mm_loadu_si128, _mm_movemask_epi8, _mm_or_si128};
            let first = _mm_loadu_si128(ptr.cast::<__m128i>());
            let last = _mm_loadu_si128(ptr.add(len - 16).cast::<__m128i>());
            let mut acc = _mm_or_si128(first, last);
            if len > 32 {
                let mid0 = _mm_loadu_si128(ptr.add(16).cast::<__m128i>());
                let mid1 = _mm_loadu_si128(ptr.add(len - 32).cast::<__m128i>());
                acc = _mm_or_si128(acc, _mm_or_si128(mid0, mid1));
            }
            return _mm_movemask_epi8(acc) == 0;
        }
        if
        // #[gamma::skip(relational.ge_to_gt, literal.int_increment, tag = "equivalent", reason = "only length eight changes: the two four-byte loads cover the same eight immutable bytes as the word loads and return the identical allocation-free ASCII result with unchanged validation counters")]
        len >= 8 {
            #[cfg_attr(
                all(target_arch = "x86_64", target_feature = "sse2"),
                expect(unused_mut, reason = "mutated only on non-SSE2 targets where 16-byte loads are unavailable")
            )]
            let mut acc = ptr.cast::<u64>().read_unaligned() | ptr.add(len - 8).cast::<u64>().read_unaligned();
            #[cfg(not(all(target_arch = "x86_64", target_feature = "sse2")))]
            {
                // #[gamma::skip(literal.int_decrement, literal.int_to_one, literal.int_to_zero, tag = "equivalent", reason = "the first eight bytes are already loaded; starting earlier only overlaps fully covered windows")]
                let mut i = 8;
                while {
                    // #[gamma::skip(relational.lt_to_le, literal.int_decrement, tag = "equivalent", reason = "the terminal word is already loaded, so including the final complete word only overlaps an in-bounds window")]
                    i + 8 < len
                } {
                    acc |= u64::from_ne_bytes(
                        bytes[
                            // #[gamma::skip(range.exclusive_to_inclusive, literal.int_increment, tag = "equivalent", reason = "the strict loop bound leaves at least nine bytes; a ninth byte only changes the unused remainder, not the first eight-byte chunk read here")]
                            i..i + 8
                        ]
                            .as_chunks::<8>()
                            .0[0],
                    );
                    // #[gamma::skip(literal.int_decrement, literal.int_to_one, tag = "equivalent", reason = "one-byte or seven-byte strides still cover every interior byte with in-bounds overlapping words, without changing allocations or validation results")]
                    // #[gamma::skip(literal.int_to_zero, stmt.delete_assign, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
                    i += 8;
                }
            }
            return acc & HIGH_BITS == 0;
        }
        if len >= 4 {
            let acc = ptr.cast::<u32>().read_unaligned() | ptr.add(len - 4).cast::<u32>().read_unaligned();
            return acc & 0x8080_8080 == 0;
        }
        if len >= 2 {
            let acc = ptr.cast::<u16>().read_unaligned() | u16::from(*ptr.add(len - 1));
            return acc & 0x8080 == 0;
        }
        len == 0 || (*ptr & 0x80) == 0
    }
}

#[inline]
fn fields_end_on_char_boundaries(bytes: &[u8], ends: &[usize]) -> bool {
    let len = bytes.len();
    for &end in ends {
        if end < len && (bytes[end] & 0xC0) == 0x80 {
            return false;
        }
    }
    true
}

fn validate_utf8(storage: &RecordStorage) -> Result<(), Utf8RecordError> {
    // #[gamma::skip(cond.always_false, tag = "equivalent", reason = "the checked byte and field-boundary validators below also accept every certified ASCII record")]
    if storage.is_ascii_certified() {
        return Ok(());
    }
    let bytes = storage.bytes();
    // #[gamma::skip(cond.always_false, tag = "equivalent", reason = "the full UTF-8 validator accepts ASCII, whose field ends cannot split continuation bytes")]
    if is_ascii(bytes) {
        return Ok(());
    }
    if is_valid_utf8_non_ascii(bytes) && fields_end_on_char_boundaries(bytes, storage.ends()) {
        return Ok(());
    }
    Err(find_invalid_utf8_field(storage))
}

#[cold]
#[inline(never)]
fn validate_non_ascii_storage_ok(storage: &RecordStorage) -> bool {
    let bytes = storage.bytes();
    // #[gamma::skip(cond.always_false, tag = "equivalent", reason = "the full UTF-8 validator and boundary walk below also accept every ASCII byte slice")]
    if is_ascii(bytes) {
        return true;
    }
    is_valid_utf8_non_ascii(bytes) && fields_end_on_char_boundaries(bytes, storage.ends())
}

#[cold]
#[inline(never)]
fn validate_utf8_fields(bytes: &[u8], ends: &[usize]) -> bool {
    // #[gamma::skip(call.replace_with_default, call_result.default, cond.always_false, logical.or_remove_left, logical.or_remove_right, logical.or_to_and, tag = "equivalent", reason = "both ASCII checks are allocation-free shortcuts; the full UTF-8 and boundary checks below also accept every ASCII slice")]
    if is_ascii_inline_64(bytes) || is_ascii(bytes) {
        return true;
    }
    is_valid_utf8_non_ascii(bytes) && fields_end_on_char_boundaries(bytes, ends)
}

fn validate_utf8_storage(storage: &RecordStorage) -> Result<(), Utf8RecordError> {
    validate_utf8(storage)
}

impl Utf8RecordStorage {
    #[inline]
    #[must_use]
    pub const fn new() -> Self {
        Self {
            storage: RecordStorage::new(),
        }
    }

    #[must_use]
    pub fn with_capacity(fields: usize, bytes: usize) -> Self {
        Self {
            storage: RecordStorage::with_capacity(fields, bytes),
        }
    }

    /// Returns whether `self` holds the exact same field boundaries and bytes as `other`.
    #[inline]
    #[must_use]
    pub fn fields_eq(&self, other: &RecordStorage) -> bool {
        self.storage.bytes() == other.bytes() && self.storage.ends() == other.ends()
    }

    /// Replaces `self` with the valid UTF-8 prefix of `source`.
    ///
    /// Returns `None` when every field in `source` is valid UTF-8, or the first
    /// invalid field index and its error when validation stops early.
    pub fn copy_valid_prefix(&mut self, source: &RecordStorage) -> Option<(usize, str::Utf8Error)> {
        let committed_len = source.ends().last().copied().unwrap_or(0);
        if source.bytes().len() == committed_len && validate_utf8(source).is_ok() {
            self.storage.clone_from(source);
            return None;
        }
        self.storage.clear();
        self.storage.set_null_aware(source.null_aware());
        self.storage.set_location(source.byte_range(), source.index());
        for (column, field) in source.iter().enumerate() {
            if source.is_null(column) == Some(true) {
                self.storage.push_null(super::MAX_FIELD_OFFSET);
                continue;
            }
            match str::from_utf8(field) {
                Ok(text) => self.storage.push_field(text.as_bytes(), super::MAX_FIELD_OFFSET),
                Err(error) => return Some((column, error)),
            }
        }
        None
    }

    #[inline(always)]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    pub fn try_from_storage(storage: RecordStorage) -> Result<Self, (RecordStorage, Utf8RecordError)> {
        if let Err(error) = validate_utf8(&storage) {
            return Err((storage, error));
        }
        Ok(Self { storage })
    }

    /// Converts `storage` to UTF-8, replacing invalid sequences with `U+FFFD`.
    ///
    /// Already-valid (including certified-ASCII) storage is returned unchanged
    /// without rechecking `max_offset`. When invalid UTF-8 or a split code
    /// point is present, every field is rebuilt into fresh storage with invalid
    /// byte sequences replaced by the 3-byte `U+FFFD` sequence.
    ///
    /// # Errors
    ///
    /// Returns [`FieldOffsetOverflow`] if lossy `U+FFFD` expansion pushes
    /// cumulative field bytes past `max_offset` (or [`super::MAX_FIELD_OFFSET`]).
    // Cold-path boxing in `repair_invalid_utf8_box` keeps `storage`
    // non-address-taken on both the certified-ASCII and valid-UTF-8 paths.
    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "inlining eliminates RecordStorage copies on the certified ASCII lossy fast path"
    )]
    pub fn from_storage_lossy(storage: RecordStorage, max_offset: usize) -> Result<Self, FieldOffsetOverflow> {
        if
        // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "certified ASCII bytes and their valid field ends always pass the allocation-free UTF-8 validator; the same storage is returned unchanged")]
        !storage.is_ascii_certified() {
            let bytes = storage.bytes();
            let ends = storage.ends();
            let valid = validate_utf8_fields(bytes, ends);
            if !valid {
                return Self::repair_invalid_utf8_box(Box::new(storage), max_offset).map(|repaired| *repaired);
            }
        }
        Ok(Self { storage })
    }

    #[cold]
    #[inline(never)]
    #[expect(
        clippy::boxed_local,
        clippy::needless_pass_by_value,
        reason = "boxing only the cold invalid-UTF-8 repair path keeps RecordStorage non-address-taken and out of sret/byval stack slots on the hot path"
    )]
    fn repair_invalid_utf8_box(storage: Box<RecordStorage>, max_offset: usize) -> Result<Box<Self>, FieldOffsetOverflow> {
        let bytes = storage.bytes();
        let ends = storage.ends();
        let mut output = Self::with_capacity(ends.len(), bytes.len());
        let mut start = 0;
        for (idx, &end) in ends.iter().enumerate() {
            output.push_lossy_field(&bytes[start..end], max_offset)?;
            if storage.is_null(idx) == Some(true) {
                let field = output.len() - 1;
                output.set_null(field, max_offset);
            }
            start = end;
        }
        output.set_null_aware(storage.null_aware());
        output.set_location(storage.byte_range(), storage.index());
        Ok(Box::new(output))
    }

    /// Appends a field, replacing invalid UTF-8 sequences with `U+FFFD`.
    ///
    /// Writes valid and replacement bytes directly into the storage buffer
    /// without allocating an intermediate `String`.
    ///
    /// # Errors
    ///
    /// Returns [`FieldOffsetOverflow`] if the cumulative byte length would
    /// exceed `max_offset` (or [`super::MAX_FIELD_OFFSET`]). On error, the
    /// storage is left with its previously committed fields intact.
    pub fn push_lossy_field(&mut self, field: &[u8], max_offset: usize) -> Result<(), FieldOffsetOverflow> {
        if
        // #[gamma::skip(logical.or_remove_left, tag = "equivalent", reason = "the allocation-free UTF-8 validator accepts every ASCII field, so either condition takes the identical push_field path")]
        is_ascii(field) || is_valid_utf8_non_ascii(field) {
            return self.storage.try_push_field(field, max_offset);
        }
        self.storage.reserve(1, field.len() + 4);
        for chunk in field.utf8_chunks() {
            let valid = chunk.valid().as_bytes();
            // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "appending an empty valid prefix neither reserves bytes nor changes ASCII flags, field ends, or metadata")]
            if !valid.is_empty() {
                self.storage.append_bytes(valid);
            }
            if !chunk.invalid().is_empty() {
                self.storage.append_bytes("\u{FFFD}".as_bytes());
            }
        }
        self.storage.try_finish_field(max_offset)
    }

    #[must_use]
    pub fn into_storage(self) -> RecordStorage {
        self.storage
    }

    #[inline]
    #[must_use]
    pub const fn storage(&self) -> &RecordStorage {
        &self.storage
    }

    #[inline(always)]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    pub fn refill_with<E>(&mut self, refill: impl FnOnce(&mut RecordStorage) -> Result<(), E>) -> Result<Result<(), E>, Utf8RecordError> {
        self.storage.clear();
        let rollback = Utf8RefillRollback {
            storage: &mut self.storage,
        };
        match refill(rollback.storage) {
            Ok(()) => {
                // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "validate_utf8_storage immediately accepts certified ASCII without reading bytes, allocating, or changing the storage")]
                if !rollback.storage.is_ascii_certified() {
                    validate_utf8_storage(rollback.storage)?;
                }
                mem::forget(rollback);
                Ok(Ok(()))
            }
            Err(error) => Ok(Err(error)),
        }
    }

    /// Refills storage without clearing the previous record first.
    ///
    /// Callers must ensure that when `refill` returns `Ok(())`, it has
    /// completely overwritten the prior record's bytes, endpoints, and NULL
    /// state. Skipping the upfront `clear()` avoids redundant work on
    /// overwriting parsers, and record metadata (`byte_range`, `index`, `len`)
    /// is captured only on the cold invalid-UTF-8 path before rollback clears
    /// the storage.
    #[inline(always)]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    #[expect(
        clippy::type_complexity,
        reason = "internal cold-path error tuple avoids exposing a one-off wrapper type"
    )]
    pub fn refill_replaced<E>(
        &mut self,
        refill: impl FnOnce(&mut RecordStorage) -> Result<(), E>,
    ) -> Result<Result<(), E>, (Utf8RecordError, Range<usize>, u64, usize)> {
        let rollback = Utf8RefillRollback {
            storage: &mut self.storage,
        };
        match refill(rollback.storage) {
            Ok(()) => {
                if !rollback.storage.is_ascii_certified()
                    && let Err(error) = validate_utf8_storage(rollback.storage)
                {
                    let range = rollback.storage.byte_range();
                    let index = rollback.storage.index();
                    let len = rollback.storage.len();
                    return Err((error, range, index, len));
                }
                mem::forget(rollback);
                Ok(Ok(()))
            }
            Err(error) => Ok(Err(error)),
        }
    }

    /// Attempt to refill storage with an ASCII-certifying parser.
    ///
    /// Returns `true` only when `refill` succeeded and certified the storage as
    /// ASCII; otherwise clears the storage on drop to preserve the UTF-8
    /// invariant and returns `false`.
    #[inline(always)]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    pub fn try_refill_ascii(&mut self, refill: impl FnOnce(&mut RecordStorage) -> bool) -> bool {
        let rollback = Utf8RefillRollback {
            storage: &mut self.storage,
        };
        if refill(rollback.storage) && rollback.storage.is_ascii_certified() {
            mem::forget(rollback);
            true
        } else {
            false
        }
    }

    /// Attempts to refill storage and validates UTF-8 before returning `Some(token)`.
    ///
    /// Uses the certified-ASCII fast path when `refill` certifies the written
    /// bytes and otherwise validates UTF-8 and field boundaries in place. If
    /// `refill` returns `None` or validation fails, only this storage is
    /// cleared on rollback; external callback side effects are not undone.
    /// Callers must defer cursor or metadata commits until `Some(token)` is
    /// returned (or manage their own rollback).
    #[inline(always)]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    pub fn try_refill_checked<T>(&mut self, refill: impl FnOnce(&mut RecordStorage) -> Option<T>) -> Option<T> {
        let rollback = Utf8RefillRollback {
            storage: &mut self.storage,
        };
        let token = refill(rollback.storage)?;
        // #[gamma::skip(logical.and_remove_left, tag = "equivalent", reason = "the fallback accepts every certified ASCII record and its field boundaries without allocation or mutation")]
        if !rollback.storage.is_ascii_certified() && !validate_non_ascii_storage_ok(rollback.storage) {
            return None;
        }
        mem::forget(rollback);
        Some(token)
    }

    /// Trait-dispatched variant of [`Self::try_refill_checked`] that validates
    /// UTF-8 before returning `Some(token)`.
    ///
    /// Acceptance and rollback semantics match [`Self::try_refill_checked`]:
    /// failure clears only this storage, so callers must defer cursor commits
    /// until `Some(token)` is returned. Using [`CheckedRefill`] allows callers
    /// to attach `#[inline(always)]` to the refill implementation instead of
    /// `FnOnce::call_once`, which LLVM may outline on the hot path.
    #[inline(always)]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    pub fn try_refill_checked_with<Ctx, T, R: CheckedRefill<Ctx, T>>(&mut self, ctx: Ctx, refill: R) -> Option<T> {
        let rollback = Utf8RefillRollback {
            storage: &mut self.storage,
        };
        let token = refill.refill(ctx, rollback.storage)?;
        // #[gamma::skip(logical.and_remove_left, tag = "equivalent", reason = "the fallback accepts every certified ASCII record and its field boundaries without allocation or mutation")]
        if !rollback.storage.is_ascii_certified() && !validate_non_ascii_storage_ok(rollback.storage) {
            return None;
        }
        mem::forget(rollback);
        Some(token)
    }

    #[inline]
    #[must_use]
    pub const fn len(&self) -> usize {
        self.storage.len()
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.storage.is_empty()
    }

    #[inline(always)]
    #[must_use]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    pub fn fields_ref(&self) -> Utf8FieldsRef<'_> {
        Utf8FieldsRef {
            fields: self.storage.fields_ref(),
        }
    }

    #[inline(always)]
    #[must_use]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    pub fn get(&self, index: usize) -> Option<&str> {
        let bytes = self.storage.get(index)?;
        // SAFETY: construction either validates the complete buffer and every
        // field endpoint or finds the buffer certified ASCII, which only this
        // crate can do and only over bytes it proved ASCII. Later mutations
        // insert or replace only whole `str` fields or remove whole fields.
        Some(unsafe { str::from_utf8_unchecked(bytes) })
    }

    #[inline]
    #[must_use]
    pub const fn iter(&self) -> Utf8FieldIter<'_> {
        Utf8FieldIter {
            fields: self.storage.iter(),
        }
    }

    #[inline]
    #[must_use]
    pub fn as_str(&self) -> &str {
        // SAFETY: the invariant upheld for `get` covers the complete buffer,
        // so it is valid UTF-8.
        unsafe { str::from_utf8_unchecked(self.storage.bytes()) }
    }

    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        self.storage.bytes()
    }

    #[must_use]
    pub fn ends(&self) -> &[usize] {
        self.storage.ends()
    }

    #[must_use]
    pub fn range(&self, index: usize) -> Option<Range<usize>> {
        self.storage.range(index)
    }

    #[must_use]
    pub fn is_null(&self, index: usize) -> Option<bool> {
        self.storage.is_null(index)
    }

    #[must_use]
    pub const fn null_aware(&self) -> bool {
        self.storage.null_aware()
    }

    pub fn set_null_aware(&mut self, null_aware: bool) {
        self.storage.set_null_aware(null_aware);
    }

    #[must_use]
    pub fn byte_range(&self) -> Range<usize> {
        self.storage.byte_range()
    }

    #[must_use]
    pub const fn index(&self) -> u64 {
        self.storage.index()
    }

    pub fn set_location(&mut self, byte_range: Range<usize>, index: u64) {
        self.storage.set_location(byte_range, index);
    }

    #[must_use]
    pub const fn byte_capacity(&self) -> usize {
        self.storage.byte_capacity()
    }

    #[must_use]
    pub const fn field_capacity(&self) -> usize {
        self.storage.field_capacity()
    }

    pub fn reserve(&mut self, additional_fields: usize, additional_bytes: usize) {
        self.storage.reserve(additional_fields, additional_bytes);
    }

    pub fn clear(&mut self) {
        self.storage.clear();
    }

    pub fn shrink_to_fit(&mut self) {
        self.storage.shrink_to_fit();
    }

    pub fn push_field(&mut self, field: &str, max_offset: usize) {
        self.storage.push_field(field.as_bytes(), max_offset);
    }

    pub fn push_null(&mut self, max_offset: usize) {
        self.storage.push_null(max_offset);
    }

    pub fn set_field(&mut self, index: usize, field: &str, max_offset: usize) -> bool {
        self.storage.set_field(index, field.as_bytes(), max_offset)
    }

    #[inline(always)]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    pub fn try_set_field_equal(&mut self, index: usize, field: &str) -> Option<bool> {
        self.storage.try_set_field_equal(index, field.as_bytes())
    }

    pub fn set_null(&mut self, index: usize, max_offset: usize) -> bool {
        self.storage.set_null(index, max_offset)
    }

    pub fn truncate(&mut self, len: usize) {
        self.storage.truncate(len);
    }
}

/// Double-ended iterator over the fields of a [`Utf8RecordStorage`].
#[derive(Clone, Debug)]
pub struct Utf8FieldIter<'a> {
    fields: FieldIter<'a>,
}

impl<'a> Iterator for Utf8FieldIter<'a> {
    type Item = &'a str;

    #[inline(always)]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    fn next(&mut self) -> Option<Self::Item> {
        let field = self.fields.next()?;
        // SAFETY: the fields come from a `Utf8RecordStorage`, whose buffer is
        // valid UTF-8 and whose every endpoint is a character boundary, as
        // `Utf8RecordStorage::get` relies on.
        Some(unsafe { str::from_utf8_unchecked(field) })
    }

    fn nth(&mut self, n: usize) -> Option<Self::Item> {
        let field = self.fields.nth(n)?;
        // SAFETY: as in `next`.
        Some(unsafe { str::from_utf8_unchecked(field) })
    }

    #[inline(always)]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    fn fold<B, F>(self, init: B, mut f: F) -> B
    where
        F: FnMut(B, Self::Item) -> B,
    {
        self.fields.fold(init, |acc, field| {
            // SAFETY: as in `next`.
            f(acc, unsafe { str::from_utf8_unchecked(field) })
        })
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.fields.size_hint()
    }

    fn count(self) -> usize {
        self.fields.count()
    }

    fn last(mut self) -> Option<Self::Item> {
        self.next_back()
    }
}

impl DoubleEndedIterator for Utf8FieldIter<'_> {
    #[inline]
    fn next_back(&mut self) -> Option<Self::Item> {
        let field = self.fields.next_back()?;
        // SAFETY: as in `next`.
        Some(unsafe { str::from_utf8_unchecked(field) })
    }
}

impl ExactSizeIterator for Utf8FieldIter<'_> {}

impl<'a> IntoIterator for &'a Utf8RecordStorage {
    type Item = &'a str;
    type IntoIter = Utf8FieldIter<'a>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}
