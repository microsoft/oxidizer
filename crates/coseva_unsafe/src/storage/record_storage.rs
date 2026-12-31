// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Invariant-owning storage for byte and UTF-8 records.

use alloc::alloc::Layout;
#[cfg(not(test))]
use alloc::alloc::{alloc, dealloc, handle_alloc_error, realloc};
use alloc::vec::Vec;
#[cfg(test)]
use core::cell::Cell;
use core::hash::{Hash, Hasher};
use core::marker::PhantomData;
use core::ops::Range;
use core::ptr::{self, NonNull};
use core::{fmt, mem, slice};

use crate::reclaim::{EXCESS_FACTOR, FLOOR};

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod allocation_test_support;
#[cfg(test)]
use allocation_test_support::{alloc, dealloc, handle_alloc_error, realloc};

const NULL_END_FLAG: usize = 1 << (usize::BITS - 1);
pub const MAX_FIELD_OFFSET: usize = NULL_END_FLAG - 1;
const END_NULL_AWARE_FLAG: usize = 1 << (usize::BITS - 1);
const END_NOT_ASCII_FLAG: usize = 1 << (usize::BITS - 2);
const END_FLAGS_MASK: usize = END_NULL_AWARE_FLAG | END_NOT_ASCII_FLAG;
const END_CAP_MASK: usize = !END_FLAGS_MASK;
const EMPTY_BYTE_RANGE: Range<usize> = Range {
    start: usize::MIN,
    end: usize::MIN,
};

#[cfg(test)]
std::thread_local! {
    static NULL_PROBES: Cell<usize> = const { Cell::new(0) };
    static SHIFTED_END_UPDATES: Cell<usize> = const { Cell::new(0) };
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum TextValidity {
    Ascii,
    #[default]
    Unknown,
}

#[must_use]
pub const fn end_offset(raw: usize) -> usize {
    raw & !NULL_END_FLAG
}

#[must_use]
pub const fn end_is_null(raw: usize) -> bool {
    raw & NULL_END_FLAG != 0
}

#[cold]
#[inline(never)]
#[track_caller]
#[expect(
    clippy::panic,
    reason = "explicit cold-path invariant violation for field offsets exceeding max_offset"
)]
fn panic_offset_out_of_bounds(offset: usize, max_offset: usize) -> ! {
    panic!(
        "field offset {offset} exceeds effective max_offset bound {max_offset} \
         (packed field end offsets must stay within max_offset and clear of the NULL flag bit)"
    );
}

#[inline]
#[track_caller]
fn assert_offset_bounded(offset: usize, max_offset: usize) {
    if offset > max_offset {
        panic_offset_out_of_bounds(offset, max_offset);
    }
}

/// Error returned by [`encode_end_bounded`] when an offset exceeds the
/// effective bound (`max_offset.min(MAX_FIELD_OFFSET)`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FieldOffsetOverflow {
    offset: usize,
    max_offset: usize,
}

impl FieldOffsetOverflow {
    /// Returns the offset that exceeded the bound.
    #[must_use]
    pub const fn offset(self) -> usize {
        self.offset
    }

    /// Returns the effective maximum offset that was enforced.
    #[must_use]
    pub const fn max_offset(self) -> usize {
        self.max_offset
    }
}

impl fmt::Display for FieldOffsetOverflow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "field offset {} exceeds effective max_offset bound {} (packed field end offsets must stay within max_offset and clear of the NULL flag bit)",
            self.offset, self.max_offset
        )
    }
}

impl core::error::Error for FieldOffsetOverflow {}

/// Encodes one cumulative field end offset with its explicit-NULL flag,
/// clamping `max_offset` to [`MAX_FIELD_OFFSET`].
///
/// # Errors
///
/// Returns [`FieldOffsetOverflow`] if `offset > max_offset.min(MAX_FIELD_OFFSET)`.
pub const fn encode_end_bounded(offset: usize, is_null: bool, max_offset: usize) -> Result<usize, FieldOffsetOverflow> {
    let limit = if max_offset < MAX_FIELD_OFFSET {
        max_offset
    } else {
        MAX_FIELD_OFFSET
    };
    if offset > limit {
        return Err(FieldOffsetOverflow { offset, max_offset: limit });
    }
    Ok(if is_null { offset | NULL_END_FLAG } else { offset })
}

/// Tagged inline-or-heap bitset of explicit-NULL field indices.
///
/// When bit 0 is `0`, bits `1..` hold NULL flags for fields `0..INLINE_BITS`
/// (fields `0..63` on 64-bit targets) with zero heap allocation; an empty
/// inline value is `0`. When bit 0 is `1`, the masked value is a heap
/// `*mut u64` holding `[cap_words, len_words, words..]`; a cleared heap value
/// sets `len_words = 0` while still owning its allocation until dropped.
struct NullBits(usize);

#[cfg(test)]
mod focused_tests;

// SAFETY: `NullBits` uniquely owns its heap allocation when tagged as a pointer.
unsafe impl Send for NullBits {}
// SAFETY: `NullBits` only exposes shared reads through `&self`.
unsafe impl Sync for NullBits {}

impl NullBits {
    const INLINE_BITS: usize = (usize::BITS - 1) as usize;

    const fn new() -> Self {
        Self(0)
    }

    const fn is_heap(&self) -> bool {
        (self.0 & 1) != 0
    }

    const fn heap_ptr(&self) -> *mut u64 {
        (self.0 & !1) as *mut u64
    }

    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "grouped pointer and SIMD operations share a single verified safety precondition"
    )]
    fn is_empty_fast(&self) -> bool {
        if !self.is_heap() {
            return self.0 == 0;
        }
        // SAFETY: heap tag guarantees a valid `[cap_words, len_words, ...]` pointer.
        unsafe { *self.heap_ptr().add(1) == 0 }
    }

    fn is_null(&self, index: usize) -> bool {
        #[cfg(test)]
        NULL_PROBES.set(NULL_PROBES.get() + 1);
        if !self.is_heap() {
            return index < Self::INLINE_BITS && ((self.0 >> (index + 1)) & 1) != 0;
        }
        self.is_null_slow(index)
    }

    #[expect(clippy::cast_possible_truncation, reason = "null bitset word counts are stored from usize")]
    const fn word_count(raw: u64) -> usize {
        raw as usize
    }

    #[cold]
    #[inline(never)]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "grouped pointer and SIMD operations share a single verified safety precondition"
    )]
    fn is_null_slow(&self, index: usize) -> bool {
        let word = index / 64;
        // SAFETY: heap tag guarantees `[cap_words, len_words, words..]`.
        unsafe {
            let ptr = self.heap_ptr();
            let len = Self::word_count(*ptr.add(1));
            if word >= len {
                return false;
            }
            let w = *ptr.add(2 + word);
            (w >> (index % 64)) & 1 != 0
        }
    }

    fn clear(&mut self) {
        if self.is_heap() {
            self.clear_slow();
        } else {
            self.0 = 0;
        }
    }

    #[cold]
    #[inline(never)]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "grouped pointer and SIMD operations share a single verified safety precondition"
    )]
    fn clear_slow(&mut self) {
        // SAFETY: heap tag guarantees `[cap_words, len_words, ...]`.
        unsafe {
            *self.heap_ptr().add(1) = 0;
        }
    }

    fn set(&mut self, index: usize, value: bool) {
        if !self.is_heap() && index < Self::INLINE_BITS {
            let bit = 2_usize << index;
            if value {
                self.0 |= bit;
            } else {
                self.0 &= !bit;
            }
            return;
        }
        // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "set_slow(false) on inline storage returns without allocating or changing any bits")]
        if value || self.is_heap() {
            self.set_slow(index, value);
        }
    }

    #[cold]
    #[inline(never)]
    #[expect(
        clippy::cast_ptr_alignment,
        reason = "layout uses Layout::array::<u64> which guarantees u64 alignment"
    )]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "grouped pointer and SIMD operations share a single verified safety precondition"
    )]
    fn set_slow(&mut self, index: usize, value: bool) {
        let word = index / 64;
        let bit = 1_u64 << (index % 64);
        if value {
            // SAFETY: allocates or grows `[cap_words, len_words, words..]` with valid layout.
            unsafe {
                if self.is_heap() {
                    let mut ptr = self.heap_ptr();
                    let cap = Self::word_count(*ptr);
                    let len = Self::word_count(*ptr.add(1));
                    if word >= cap {
                        let new_cap = (word + 1).max(cap.saturating_mul(2));
                        let old_layout = Layout::array::<u64>(2 + cap).expect("null bitset layout");
                        let new_layout = Layout::array::<u64>(2 + new_cap).expect("null bitset layout overflow");
                        let raw = realloc(ptr.cast::<u8>(), old_layout, new_layout.size()).cast::<u64>();
                        if raw.is_null() {
                            handle_alloc_error(new_layout);
                        }
                        #[cfg(test)]
                        assert!(!raw.is_null(), "allocation failure must not return NULL");
                        *raw = new_cap as u64;
                        self.0 = (raw as usize) | 1;
                        ptr = raw;
                    }
                    if word >= len {
                        ptr::write_bytes(ptr.add(2 + len), 0, word + 1 - len);
                        *ptr.add(1) = (word + 1) as u64;
                    }
                    *ptr.add(2 + word) |= bit;
                } else {
                    let inline_word0 = (self.0 >> 1) as u64;
                    let cap = (word + 1).max(4);
                    let layout = Layout::array::<u64>(2 + cap).expect("null bitset layout overflow");
                    let raw = alloc(layout).cast::<u64>();
                    if raw.is_null() {
                        handle_alloc_error(layout);
                    }
                    #[cfg(test)]
                    assert!(!raw.is_null(), "allocation failure must not return NULL");
                    *raw = cap as u64;
                    *raw.add(1) = (word + 1) as u64;
                    ptr::write_bytes(raw.add(2), 0, word + 1);
                    *raw.add(2) = inline_word0;
                    *raw.add(2 + word) |= bit;
                    self.0 = (raw as usize) | 1;
                }
            }
        } else {
            assert!(self.is_heap(), "set only clears slow-path bits when storage is heap-backed");
            // SAFETY: heap tag guarantees `[cap_words, len_words, words..]`.
            unsafe {
                let ptr = self.heap_ptr();
                let len = Self::word_count(*ptr.add(1));
                if word < len {
                    *ptr.add(2 + word) &= !bit;
                }
            }
        }
    }

    #[inline(always)]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    fn truncate(&mut self, new_len: usize) {
        if self.is_heap() {
            self.truncate_slow(new_len);
        } else if new_len < Self::INLINE_BITS {
            self.0 &= (2_usize << new_len) - {
                // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "subtracting two instead of one only clears bit zero, which is already zero for every inline bitset")]
                1
            };
        }
    }

    #[cold]
    #[inline(never)]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "grouped pointer and SIMD operations share a single verified safety precondition"
    )]
    fn truncate_slow(&mut self, new_len: usize) {
        let words = new_len.div_ceil(64);
        // SAFETY: heap tag guarantees `[cap_words, len_words, words..]`.
        unsafe {
            let ptr = self.heap_ptr();
            let len = Self::word_count(*ptr.add(1));
            let new_words = len.min(words);
            *ptr.add(1) = new_words as u64;
            let rem = new_len % 64;
            if rem != 0 && new_words == words {
                *ptr.add(2 + new_words - 1) &= (1_u64 << rem) - 1;
            }
        }
    }

    #[cold]
    #[inline(never)]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "grouped pointer and SIMD operations share a single verified safety precondition"
    )]
    fn drop_slow(&mut self) {
        #[cfg(test)]
        assert!(self.is_heap(), "only heap-tagged NULL storage may be deallocated");
        // SAFETY: heap tag guarantees `Layout::array::<u64>(2 + cap)`.
        unsafe {
            let ptr = self.heap_ptr();
            let cap = Self::word_count(*ptr);
            let layout = Layout::array::<u64>(2 + cap).expect("null bitset layout");
            dealloc(ptr.cast::<u8>(), layout);
            self.0 = 0;
        }
    }

    #[cold]
    #[inline(never)]
    #[expect(
        clippy::cast_ptr_alignment,
        reason = "layout uses Layout::array::<u64> which guarantees u64 alignment"
    )]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "grouped pointer and SIMD operations share a single verified safety precondition"
    )]
    fn clone_slow(&self) -> Self {
        #[cfg(test)]
        assert!(self.is_heap(), "only heap-tagged NULL storage may be copied");
        // SAFETY: heap tag guarantees `len` initialized words at offset 2.
        unsafe {
            let ptr = self.heap_ptr();
            let len = Self::word_count(*ptr.add(1));
            if len == 0 {
                // #[gamma::skip(return_value.default, reason = "NullBits::default delegates directly to this same Self::new()")]
                return Self::new();
            }
            let layout = Layout::array::<u64>(2 + len).expect("null bitset layout");
            let raw = alloc(layout).cast::<u64>();
            if raw.is_null() {
                handle_alloc_error(layout);
            }
            #[cfg(test)]
            assert!(!raw.is_null(), "allocation failure must not return NULL");
            *raw = len as u64;
            *raw.add(1) = len as u64;
            ptr::copy_nonoverlapping(ptr.add(2), raw.add(2), len);
            Self((raw as usize) | 1)
        }
    }

    #[inline(always)]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    fn clone_from_bits(&mut self, source: &Self) {
        if !source.is_heap() && !self.is_heap() {
            self.0 = source.0;
        } else {
            self.clone_from_slow(source);
        }
    }

    #[cold]
    #[inline(never)]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "grouped pointer and SIMD operations share a single verified safety precondition"
    )]
    fn clone_from_slow(&mut self, source: &Self) {
        if !source.is_heap() {
            // `self` is heap-allocated, `source` is inline.
            // SAFETY: heap tag guarantees `cap >= 1`.
            unsafe {
                let ptr = self.heap_ptr();
                if source.0 == 0 {
                    *ptr.add(1) = 0;
                } else {
                    *ptr.add(1) = 1;
                    *ptr.add(2) = (source.0 >> 1) as u64;
                }
            }
            return;
        }
        // SAFETY: `source` is heap-allocated.
        unsafe {
            let src_ptr = source.heap_ptr();
            let src_len = Self::word_count(*src_ptr.add(1));
            if
            // #[gamma::skip(cond.always_false, tag = "equivalent", reason = "the following paths also clear an empty source: heap destinations write length zero and copy zero words, inline destinations receive allocation-free clone_slow Self::new")]
            src_len == 0 {
                self.clear();
                return;
            }
            if self.is_heap() {
                let dst_ptr = self.heap_ptr();
                if Self::word_count(*dst_ptr) >= src_len {
                    *dst_ptr.add(1) = src_len as u64;
                    ptr::copy_nonoverlapping(src_ptr.add(2), dst_ptr.add(2), src_len);
                    return;
                }
            }
            *self = source.clone_slow();
        }
    }
}

impl Default for NullBits {
    #[inline(always)]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for NullBits {
    #[inline(always)]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    fn drop(&mut self) {
        if self.is_heap() {
            self.drop_slow();
        }
    }
}

impl Clone for NullBits {
    #[inline(always)]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    fn clone(&self) -> Self {
        if self.is_heap() { self.clone_slow() } else { Self(self.0) }
    }
}

impl fmt::Debug for NullBits {
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "grouped pointer and SIMD operations share a single verified safety precondition"
    )]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_heap() {
            // SAFETY: heap tag guarantees `len` initialized words at offset 2.
            let words = unsafe {
                let ptr = self.heap_ptr();
                let len = Self::word_count(*ptr.add(1));
                slice::from_raw_parts(ptr.add(2), len)
            };
            f.debug_list().entries(words).finish()
        } else if self.0 == 0 {
            f.debug_list().finish()
        } else {
            f.debug_list().entry(&((self.0 >> 1) as u64)).finish()
        }
    }
}

/// Cumulative untagged field end offsets with a permanent leading `0` sentinel.
///
/// `cap` packs the field capacity in the low bits (`cap & END_CAP_MASK`, read
/// via [`Self::capacity`]) and two metadata flags in the top two bits:
/// - `END_NULL_AWARE_FLAG`: set when NULL-aware mode is active.
/// - `END_NOT_ASCII_FLAG`: inverted one-way ASCII certificate; `0` means the
///   stored bytes are certified ASCII, while `1` means certification is absent
///   (including empty or all-ASCII storage after non-certified mutation).
///
/// Because `cap` carries those flags, a nonzero raw `cap` word can still have
/// `capacity() == 0` and own no heap allocation. When `capacity() == 0`, `ptr`
/// is dangling and `len == 0`. When `capacity() > 0`, `ptr` owns a heap
/// allocation of `capacity() + 1` `usize` slots where `ptr[0] == 0` and
/// `ptr[1..=len]` store the field end offsets. `len` is the exact field count
/// and `capacity()` is the exact field capacity.
pub(crate) struct EndOffsets {
    ptr: NonNull<usize>,
    cap: usize,
    len: usize,
}

// SAFETY: `EndOffsets` uniquely owns its heap allocation when `cap > 0`.
unsafe impl Send for EndOffsets {}
// SAFETY: `EndOffsets` only exposes shared reads through `&self`.
unsafe impl Sync for EndOffsets {}

impl EndOffsets {
    #[inline(always)]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    pub(crate) const fn new() -> Self {
        Self {
            ptr: NonNull::dangling(),
            cap: 0,
            len: 0,
        }
    }

    pub(crate) fn with_capacity(fields: usize) -> Self {
        if fields == 0 {
            // #[gamma::skip(return_value.default, reason = "EndOffsets::default delegates directly to this same Self::new()")]
            return Self::new();
        }
        let mut ends = Self::new();
        ends.alloc_exact(fields);
        ends
    }

    #[expect(
        clippy::cast_ptr_alignment,
        reason = "layout uses Layout::array::<usize> which guarantees usize alignment"
    )]
    fn alloc_exact(&mut self, cap: usize) {
        let slots = cap.checked_add(1).expect("field offset capacity overflow");
        let layout = Layout::array::<usize>(slots).expect("field offset layout overflow");
        // SAFETY: `slots >= 2` so `layout.size() > 0`.
        let raw = unsafe { alloc(layout).cast::<usize>() };
        let Some(ptr) = NonNull::new(raw) else {
            handle_alloc_error(layout);
        };
        // SAFETY: slot 0 is within the newly allocated `slots`-element buffer.
        unsafe {
            ptr.as_ptr().write(0);
        }
        self.ptr = ptr;
        self.cap = (self.cap & END_FLAGS_MASK) | cap;
    }

    #[inline(always)]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    pub(crate) const fn len(&self) -> usize {
        self.len
    }

    #[inline(always)]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    pub(crate) const fn capacity(&self) -> usize {
        self.cap & END_CAP_MASK
    }

    #[inline(always)]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    pub(super) const fn null_aware(&self) -> bool {
        (self.cap & END_NULL_AWARE_FLAG) != 0
    }

    #[inline(always)]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    pub(super) fn set_null_aware(&mut self, null_aware: bool) {
        if null_aware {
            self.cap |= END_NULL_AWARE_FLAG;
        } else {
            self.cap &= !END_NULL_AWARE_FLAG;
        }
    }

    #[inline(always)]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    pub(crate) const fn all_ascii(&self) -> bool {
        (self.cap & END_NOT_ASCII_FLAG) == 0
    }

    #[inline(always)]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    pub(crate) fn set_all_ascii(&mut self, all_ascii: bool) {
        if all_ascii {
            self.cap &= !END_NOT_ASCII_FLAG;
        } else {
            self.cap |= END_NOT_ASCII_FLAG;
        }
    }

    #[inline(always)]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    fn clear_flags(&mut self) {
        self.cap &= END_CAP_MASK;
    }

    #[inline(always)]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    pub(crate) const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Returns a raw pointer to slot `0` (the leading `0` sentinel).
    ///
    /// Valid for reads over `0..=self.len` whenever `self.len > 0` (which
    /// implies `self.capacity() > 0`).
    #[inline(always)]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    pub(super) const fn raw_ptr(&self) -> *const usize {
        self.ptr.as_ptr()
    }

    /// Returns a mutable pointer to slot `1` (the first field end offset).
    ///
    /// Callers must ensure `self.capacity() > 0` before calling this method.
    #[inline(always)]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    pub(crate) fn as_mut_ptr(&mut self) -> *mut usize {
        debug_assert!(self.capacity() > 0);
        // SAFETY: when `capacity() > 0`, the allocation has `cap + 1 >= 2` slots.
        unsafe { self.ptr.as_ptr().add(1) }
    }

    /// Set the number of initialized field end offsets in slots `1..=new_len`.
    ///
    /// # Safety
    ///
    /// `new_len <= self.capacity()`, and slots `1..=new_len` must be initialized.
    #[inline(always)]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    pub(crate) unsafe fn set_len(&mut self, new_len: usize) {
        debug_assert!(new_len <= self.capacity());
        self.len = new_len;
    }

    #[inline(always)]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "grouped pointer and SIMD operations share a single verified safety precondition"
    )]
    pub(crate) const fn as_slice(&self) -> &[usize] {
        if self.len == 0 {
            &[]
        } else {
            #[cfg(test)]
            assert!(self.capacity() > 0, "offset slices require a live allocation");
            // SAFETY: `self.len > 0` implies `self.cap >= self.len`, so slots `1..=len` are initialized.
            unsafe { slice::from_raw_parts(self.ptr.as_ptr().add(1), self.len) }
        }
    }

    #[inline(always)]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "grouped pointer and SIMD operations share a single verified safety precondition"
    )]
    pub(super) fn as_mut_slice(&mut self) -> &mut [usize] {
        if self.len == 0 {
            &mut []
        } else {
            #[cfg(test)]
            assert!(self.capacity() > 0, "offset slices require a live allocation");
            // SAFETY: `self.len > 0` implies `self.cap >= self.len`, so slots `1..=len` are initialized.
            unsafe { slice::from_raw_parts_mut(self.ptr.as_ptr().add(1), self.len) }
        }
    }

    #[inline(always)]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    pub(crate) fn clear(&mut self) {
        self.len = 0;
    }

    #[inline(always)]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    pub(crate) fn truncate(&mut self, len: usize) {
        // #[gamma::skip(relational.lt_to_le, tag = "equivalent", reason = "when lengths are equal this only assigns the existing initialized length back to itself")]
        if len < self.len {
            #[cfg(test)]
            assert!(len <= self.len, "truncation cannot expose uninitialized offsets");
            self.len = len;
        }
    }

    #[inline(always)]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    pub(crate) fn reserve(&mut self, additional: usize) {
        if self.capacity() - self.len < additional {
            self.grow(additional);
        }
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn grow(&mut self, additional: usize) {
        let required = self.len.checked_add(additional).expect("field offset capacity overflow");
        let cur_cap = self.capacity();
        if cur_cap == 0 {
            let new_cap = required.max(8);
            self.alloc_exact(new_cap);
            return;
        }
        let new_cap = required.max(cur_cap.saturating_mul(2));
        let old_slots = cur_cap + 1;
        let new_slots = new_cap.checked_add(1).expect("field offset capacity overflow");
        let old_layout = Layout::array::<usize>(old_slots).expect("field offset layout");
        let new_layout = Layout::array::<usize>(new_slots).expect("field offset layout overflow");
        // SAFETY: `self.ptr` was allocated with `old_layout` and `new_layout.size() > 0`.
        let ptr = unsafe { realloc(self.ptr.as_ptr().cast::<u8>(), old_layout, new_layout.size()) };
        #[expect(
            clippy::cast_ptr_alignment,
            reason = "layout uses Layout::array::<usize> which guarantees usize alignment"
        )]
        let Some(ptr) = NonNull::new(ptr.cast::<usize>()) else {
            handle_alloc_error(new_layout);
        };
        self.ptr = ptr;
        self.cap = (self.cap & END_FLAGS_MASK) | new_cap;
    }

    #[inline(always)]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "grouped pointer and SIMD operations share a single verified safety precondition"
    )]
    pub(crate) fn push(&mut self, end: usize) {
        if self.len == self.capacity() {
            // #[gamma::skip(literal.int_decrement, tag = "equivalent", reason = "grow(0) chooses the same capacity: an empty owner has the minimum eight slots, and doubling any nonempty full owner already provides at least one new slot")]
            self.grow(1);
        }
        // SAFETY: `self.len < self.capacity()`, so slot `self.len + 1` is within capacity.
        unsafe {
            self.ptr.as_ptr().add(self.len + 1).write(end);
        }
        self.len += 1;
    }

    /// Push a field end offset into a pre-reserved slot.
    ///
    /// # Safety
    ///
    /// Caller must ensure `self.len < self.capacity()`.
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    #[inline(always)]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "grouped pointer and SIMD operations share a single verified safety precondition"
    )]
    pub(crate) unsafe fn push_reserved(&mut self, end: usize) {
        debug_assert!(self.len < self.capacity());
        // SAFETY: caller guarantees `self.len < self.capacity()`, so slot `self.len + 1` is within capacity.
        unsafe {
            self.ptr.as_ptr().add(self.len + 1).write(end);
        }
        self.len += 1;
    }

    #[expect(
        clippy::cast_ptr_alignment,
        reason = "layout uses Layout::array::<usize> which guarantees usize alignment"
    )]
    pub(super) fn shrink_to_fit(&mut self) {
        let cap = self.capacity();
        if cap == 0 {
            return;
        }
        #[cfg(test)]
        assert!(cap > 0, "shrinking requires a live allocation");
        if self.len == 0 {
            self.drop_slow();
            return;
        }
        if self.len < cap {
            let old_layout = Layout::array::<usize>(cap + 1).expect("field offset layout");
            let new_layout = Layout::array::<usize>(self.len + 1).expect("field offset layout");
            // SAFETY: `self.ptr` was allocated with `old_layout`, `self.len + 1 >= 2`.
            let ptr = unsafe { realloc(self.ptr.as_ptr().cast::<u8>(), old_layout, new_layout.size()) };
            let Some(ptr) = NonNull::new(ptr.cast::<usize>()) else {
                handle_alloc_error(new_layout);
            };
            self.ptr = ptr;
            self.cap = (self.cap & END_FLAGS_MASK) | self.len;
        }
    }

    #[cold]
    #[inline(never)]
    #[expect(
        clippy::cast_ptr_alignment,
        reason = "layout uses Layout::array::<usize> which guarantees usize alignment"
    )]
    pub(crate) fn reclaim(&mut self) {
        let capacity = self.capacity();
        if capacity == 0 {
            return;
        }
        #[cfg(test)]
        assert!(capacity > 0, "reclaiming requires a live allocation");
        let keep = self.len.max(FLOOR);
        if (capacity - 1) / EXCESS_FACTOR < keep {
            return;
        }
        let old_layout = Layout::array::<usize>(capacity + 1).expect("field offset layout");
        let new_layout = Layout::array::<usize>(keep + 1).expect("field offset layout");
        // SAFETY: `self.ptr` was allocated with `old_layout`, `keep + 1 >= 2`.
        let ptr = unsafe { realloc(self.ptr.as_ptr().cast::<u8>(), old_layout, new_layout.size()) };
        let Some(ptr) = NonNull::new(ptr.cast::<usize>()) else {
            handle_alloc_error(new_layout);
        };
        self.ptr = ptr;
        self.cap = (self.cap & END_FLAGS_MASK) | keep;
    }

    #[cold]
    #[inline(never)]
    fn drop_slow(&mut self) {
        #[cfg(test)]
        assert!(self.capacity() > 0, "only allocated offsets may be deallocated");
        let layout = Layout::array::<usize>(self.capacity() + 1).expect("field offset layout");
        // SAFETY: `self.ptr` was allocated with `layout`.
        unsafe {
            dealloc(self.ptr.as_ptr().cast::<u8>(), layout);
        }
        self.ptr = NonNull::dangling();
        self.cap &= END_FLAGS_MASK;
        // #[gamma::skip(stmt.delete_assign, tag = "equivalent", reason = "shrink_to_fit calls this only with length zero; the only other caller is Drop, after which the owner's length cannot be observed")]
        self.len = 0;
    }

    #[cold]
    #[inline(never)]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "grouped pointer and SIMD operations share a single verified safety precondition"
    )]
    fn clone_slow(&self) -> Self {
        #[cfg(test)]
        assert!(self.len > 0, "offset cloning requires a live destination allocation");
        let mut copy = Self::with_capacity(self.len);
        // SAFETY: by `EndOffsets`'s invariant, `self` holds initialized offsets
        // in slots `1..=self.len`. `copy` is a distinct allocation with
        // capacity `self.len` (slots `1..=self.len` writable), and this copy
        // initializes them before `copy.len` is updated.
        unsafe {
            ptr::copy_nonoverlapping(self.ptr.as_ptr().add(1), copy.ptr.as_ptr().add(1), self.len);
        }
        copy.cap |= self.cap & END_FLAGS_MASK;
        copy.len = self.len;
        copy
    }

    #[inline]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "grouped pointer and SIMD operations share a single verified safety precondition"
    )]
    pub(super) fn clone_from_offsets(&mut self, source: &Self) {
        let flags = source.cap & END_FLAGS_MASK;
        if source.len == 0 {
            self.len = 0;
            self.cap = (self.cap & END_CAP_MASK) | flags;
            return;
        }
        if self.capacity() < source.len {
            self.len = 0;
            self.grow(source.len);
        }
        #[cfg(test)]
        assert!(
            source.capacity() > 0 && self.capacity() > 0,
            "offset copies require live source and destination allocations"
        );
        // SAFETY: `self.capacity() >= source.len > 0`; slots `1..=source.len` are valid and non-overlapping.
        unsafe {
            ptr::copy_nonoverlapping(source.ptr.as_ptr().add(1), self.ptr.as_ptr().add(1), source.len);
        }
        self.cap = (self.cap & END_CAP_MASK) | flags;
        self.len = source.len;
    }
}

impl Default for EndOffsets {
    #[inline(always)]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for EndOffsets {
    #[inline(always)]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    fn drop(&mut self) {
        if self.capacity() != 0 {
            self.drop_slow();
        }
    }
}

impl Clone for EndOffsets {
    #[inline(always)]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    fn clone(&self) -> Self {
        if self.len == 0 {
            let cap = self.cap & END_FLAGS_MASK;
            #[cfg(test)]
            assert_eq!(cap & !END_FLAGS_MASK, 0, "an empty clone owns no allocation");
            Self {
                ptr: NonNull::dangling(),
                cap,
                len: 0,
            }
        } else {
            self.clone_slow()
        }
    }
}

impl fmt::Debug for EndOffsets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.as_slice().fmt(f)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct RecordFieldsRef<'a> {
    bytes: *const u8,
    ends: *const usize,
    len: usize,
    _marker: PhantomData<&'a [u8]>,
}

// SAFETY: `RecordFieldsRef<'a>` is a shared, read-only view over `&'a RecordStorage`,
// which is `Send + Sync`.
unsafe impl Send for RecordFieldsRef<'_> {}
// SAFETY: `RecordFieldsRef<'a>` exposes only shared immutable slices over `&'a RecordStorage`.
unsafe impl Sync for RecordFieldsRef<'_> {}

impl<'a> RecordFieldsRef<'a> {
    #[inline(always)]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    pub(crate) const fn into_raw_parts(self) -> (*const u8, *const usize, usize) {
        (self.bytes, self.ends, self.len)
    }

    #[inline(always)]
    #[must_use]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "grouped pointer and SIMD operations share a single verified safety precondition"
    )]
    pub fn get(&self, index: usize) -> Option<&'a [u8]> {
        if index >= self.len {
            return None;
        }
        // SAFETY: `index < self.len` implies the borrowed `EndOffsets` table
        // has initialized slots `0..=self.len`, so `ends.add(index)` and
        // `ends.add(index + 1)` are readable. By `RecordStorage`'s invariant,
        // the stored endpoints satisfy `start <= end <= bytes.len()`, so
        // `self.bytes.add(start)` for `end - start` bytes lies within the
        // borrowed `RecordStorage::bytes` slice.
        unsafe {
            let ptr = self.ends.add(index);
            let start = *ptr;
            let end = *ptr.add(1);
            Some(slice::from_raw_parts(self.bytes.add(start), end - start))
        }
    }
}

#[derive(Clone, Default)]
pub struct RecordStorage {
    bytes: Vec<u8>,
    /// Cumulative untagged field end offsets with a leading `0` sentinel.
    /// See [`EndOffsets`] for the packed capacity mask and `END_NULL_AWARE_FLAG` /
    /// `END_NOT_ASCII_FLAG` bit polarity.
    ends: EndOffsets,
    /// Lazily allocated bitset of explicit-NULL field indices.
    nulls: NullBits,
    byte_range: Range<usize>,
    index: u64,
}

impl fmt::Debug for RecordStorage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RecordStorage")
            .field("len", &self.len())
            .field("field_capacity", &self.field_capacity())
            .field("bytes_len", &self.bytes.len())
            .field("byte_capacity", &self.bytes.capacity())
            .field("null_aware", &self.null_aware())
            .field("byte_range", &self.byte_range)
            .field("index", &self.index)
            .finish_non_exhaustive()
    }
}

impl PartialEq for RecordStorage {
    fn eq(&self, other: &Self) -> bool {
        if self.ends() != other.ends() || self.bytes != other.bytes {
            return false;
        }
        if self.nulls.is_empty_fast() && other.nulls.is_empty_fast() {
            return true;
        }
        let len = self.len();
        (0..len).all(|i| self.nulls.is_null(i) == other.nulls.is_null(i))
    }
}

impl Eq for RecordStorage {}

impl Hash for RecordStorage {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.ends().hash(state);
        self.bytes.hash(state);
        if !self.nulls.is_empty_fast() {
            let len = self.len();
            for i in 0..len {
                if self.nulls.is_null(i) {
                    i.hash(state);
                }
            }
        }
    }
}

impl RecordStorage {
    #[inline]
    #[must_use]
    pub const fn new() -> Self {
        Self {
            bytes: Vec::new(),
            ends: EndOffsets::new(),
            nulls: NullBits::new(),
            byte_range: EMPTY_BYTE_RANGE,
            index: u64::MIN,
        }
    }

    #[must_use]
    pub fn with_capacity(fields: usize, bytes: usize) -> Self {
        Self {
            bytes: Vec::with_capacity(bytes),
            ends: EndOffsets::with_capacity(fields),
            nulls: NullBits::new(),
            byte_range: EMPTY_BYTE_RANGE,
            index: u64::MIN,
        }
    }

    #[inline(always)]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    fn is_null_bit(&self, index: usize) -> bool {
        self.nulls.is_null(index)
    }

    #[inline(always)]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    pub(crate) fn set_null_bit(&mut self, index: usize, value: bool) {
        self.nulls.set(index, value);
    }

    #[inline(always)]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    fn truncate_null_bits(&mut self, new_len: usize) {
        self.nulls.truncate(new_len);
    }

    #[inline(always)]
    #[must_use]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    pub const fn len(&self) -> usize {
        self.ends.len()
    }

    #[inline(always)]
    #[must_use]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    pub const fn is_empty(&self) -> bool {
        self.ends.is_empty()
    }

    #[inline]
    #[must_use]
    pub const fn bytes_len(&self) -> usize {
        self.bytes.len()
    }

    #[inline]
    #[must_use]
    pub const fn byte_capacity(&self) -> usize {
        self.bytes.capacity()
    }

    #[inline]
    #[must_use]
    pub const fn field_capacity(&self) -> usize {
        self.ends.capacity()
    }

    #[inline]
    #[must_use]
    pub const fn is_unallocated(&self) -> bool {
        self.ends.capacity() == 0
    }

    #[inline]
    #[must_use]
    pub const fn null_aware(&self) -> bool {
        self.ends.null_aware()
    }

    /// Record that every stored byte is ASCII.
    ///
    /// # Safety
    ///
    /// Every byte in `self.bytes()` must be ASCII. `Utf8RecordStorage` skips
    /// UTF-8 validation of certified storage and hands its bytes out as `str`.
    #[cfg(any(test, target_arch = "x86", target_arch = "x86_64"))]
    #[inline]
    pub(crate) unsafe fn certify_ascii(&mut self) {
        debug_assert!(self.bytes.is_ascii(), "only all-ASCII storage may be certified ASCII");
        self.ends.set_all_ascii(true);
    }

    /// Report whether the storage currently retains a one-way ASCII
    /// certificate for its stored bytes.
    ///
    /// `true` certifies that every byte currently in `self.bytes()` is ASCII.
    /// `false` means certification is absent and does not imply non-ASCII
    /// bytes are present: empty or all-ASCII storage can return `false` after
    /// operations that conservatively clear the certificate.
    #[inline(always)]
    #[must_use]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    pub const fn is_ascii_certified(&self) -> bool {
        self.ends.all_ascii()
    }

    /// Report [`TextValidity::Ascii`] when the storage holds bytes and every
    /// one of them is known to be ASCII.
    #[inline]
    #[must_use]
    pub const fn text_validity(&self) -> TextValidity {
        if !self.bytes.is_empty() && self.ends.all_ascii() {
            TextValidity::Ascii
        } else {
            TextValidity::Unknown
        }
    }

    #[inline]
    pub fn set_null_aware(&mut self, null_aware: bool) {
        self.ends.set_null_aware(null_aware);
    }

    #[inline]
    #[must_use]
    pub fn byte_range(&self) -> Range<usize> {
        self.byte_range.clone()
    }

    #[inline]
    #[must_use]
    pub const fn index(&self) -> u64 {
        self.index
    }

    #[inline]
    pub fn set_location(&mut self, byte_range: Range<usize>, index: u64) {
        self.byte_range = byte_range;
        self.index = index;
    }

    pub fn invalidate_source_metadata(&mut self) {
        self.byte_range.clone_from(&EMPTY_BYTE_RANGE);
        self.index.clone_from(&u64::MIN);
    }

    pub fn reserve(&mut self, additional_fields: usize, additional_bytes: usize) {
        self.bytes.reserve(additional_bytes);
        self.ends.reserve(additional_fields);
    }

    #[inline]
    pub fn reserve_storage(&mut self, fields: usize, bytes: usize) {
        self.ends.reserve(fields.saturating_sub(self.ends.len()));
        self.bytes.reserve(bytes.saturating_sub(self.bytes.len()));
    }

    #[inline]
    pub fn clear(&mut self) {
        self.clear_fields();
        self.invalidate_source_metadata();
    }

    #[inline]
    pub fn clear_fields(&mut self) {
        self.bytes.clear();
        self.ends.clear();
        self.nulls.clear();
        self.ends.clear_flags();
    }

    #[inline]
    pub fn truncate_storage(&mut self, fields: usize, bytes: usize) {
        let len = self.len();
        assert!(fields <= len, "cannot truncate storage to {fields} fields, it holds {len}");
        assert!(
            bytes <= self.bytes.len(),
            "cannot truncate storage to {bytes} bytes, it holds {}",
            self.bytes.len()
        );
        let retained_end = if fields == 0 { 0 } else { self.ends.as_slice()[fields - 1] };
        assert!(
            retained_end <= bytes,
            "cannot truncate storage to {bytes} bytes, its first {fields} fields end at byte {retained_end}"
        );
        self.ends.truncate(fields);
        self.bytes.truncate(bytes);
        if bytes == 0 {
            self.ends.set_all_ascii(true);
        }
        self.truncate_null_bits(fields);
    }

    pub fn shrink_to_fit(&mut self) {
        self.bytes.shrink_to_fit();
        self.ends.shrink_to_fit();
    }

    #[inline]
    pub fn reclaim(&mut self) {
        Self::reclaim_buffer(&mut self.bytes);
        self.ends.reclaim();
    }

    #[inline]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "grouped pointer and SIMD operations share a single verified safety precondition"
    )]
    fn reclaim_buffer<T>(buffer: &mut Vec<T>) {
        let elem_size = mem::size_of::<T>();
        if elem_size == 0 {
            return;
        }
        let capacity = buffer.capacity();
        if capacity <= FLOOR * EXCESS_FACTOR {
            return;
        }
        let len = buffer.len();
        let keep = if
        // #[gamma::skip(relational.le_to_lt, tag = "equivalent", reason = "at len FLOOR the retained capacity guard ensures the following branch also selects len FLOOR without returning or allocating differently")]
        len <= FLOOR {
            FLOOR
        } else if (capacity - 1) / EXCESS_FACTOR < len {
            return;
        } else {
            len
        };
        let old_ptr = buffer.as_mut_ptr();
        // SAFETY: `elem_size > 0` and `capacity > FLOOR * EXCESS_FACTOR > 0`,
        // so `buffer` owns a live heap allocation of `capacity` elements of `T`,
        // with `0 < keep < capacity` and `len <= keep`. Reallocating transfers
        // ownership into the new `Vec` written via `ptr::write`.
        unsafe {
            let align = mem::align_of::<T>();
            let old_layout = Layout::from_size_align_unchecked(capacity * elem_size, align);
            let new_size = keep * elem_size;
            let new_ptr = realloc(old_ptr.cast::<u8>(), old_layout, new_size);
            if new_ptr.is_null() {
                Self::reclaim_alloc_error(new_size, align);
            }
            ptr::write(buffer, Vec::from_raw_parts(new_ptr.cast::<T>(), len, keep));
        }
    }

    #[cold]
    #[inline(never)]
    fn reclaim_alloc_error(size: usize, align: usize) -> ! {
        // SAFETY: caller passed a valid non-zero allocation size and power-of-two alignment.
        handle_alloc_error(unsafe { Layout::from_size_align_unchecked(size, align) })
    }

    /// Report whether any stored field exceeds `max_bytes`.
    #[inline]
    #[must_use]
    pub fn any_field_longer_than(&self, max_bytes: usize) -> bool {
        let mut prev = 0_usize;
        for &end in self.ends.as_slice() {
            if end - prev > max_bytes {
                return true;
            }
            prev = end;
        }
        false
    }

    #[inline(always)]
    #[must_use]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    pub fn fields_ref(&self) -> RecordFieldsRef<'_> {
        RecordFieldsRef {
            bytes: self.bytes.as_ptr(),
            ends: self.ends.raw_ptr(),
            len: self.ends.len(),
            _marker: PhantomData,
        }
    }

    #[inline(always)]
    #[must_use]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "grouped pointer and SIMD operations share a single verified safety precondition"
    )]
    pub fn get(&self, index: usize) -> Option<&[u8]> {
        if index >= self.ends.len() {
            return None;
        }
        // SAFETY: `index < self.ends.len()` implies `self.ends.capacity() > 0`
        // and initialized slots `0..=self.ends.len()` in `self.ends`, so
        // `raw_ptr().add(index)` and `raw_ptr().add(index + 1)` are readable.
        // By `RecordStorage`'s invariant, the stored offsets satisfy
        // `start <= end <= self.bytes.len()`, so `start..end` is in bounds of
        // `self.bytes`.
        unsafe {
            let ptr = self.ends.raw_ptr().add(index);
            let start = *ptr;
            let end = *ptr.add(1);
            debug_assert!(
                start <= end && end <= self.bytes.len(),
                "field endpoints must be ordered and within the stored bytes"
            );
            Some(self.bytes.get_unchecked(start..end))
        }
    }

    #[must_use]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "grouped pointer and SIMD operations share a single verified safety precondition"
    )]
    pub fn range(&self, index: usize) -> Option<Range<usize>> {
        if index >= self.ends.len() {
            return None;
        }
        #[cfg(test)]
        assert!(index < self.ends.len(), "field endpoints must exist");
        // SAFETY: `index < self.ends.len()` implies slots `index` and `index + 1` are valid.
        unsafe {
            let ptr = self.ends.raw_ptr().add(index);
            Some(*ptr..*ptr.add(1))
        }
    }

    #[inline]
    #[must_use]
    pub fn is_null(&self, index: usize) -> Option<bool> {
        if index >= self.len() {
            return None;
        }
        Some(self.is_null_bit(index))
    }

    #[inline]
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    #[must_use]
    pub fn as_slice(&self) -> &[u8] {
        self.bytes()
    }

    #[inline]
    #[must_use]
    pub const fn iter(&self) -> FieldIter<'_> {
        FieldIter {
            bytes: self.bytes.as_slice(),
            ends: self.ends.as_slice(),
            start: 0,
        }
    }

    #[inline]
    #[must_use]
    pub fn ends(&self) -> &[usize] {
        self.ends.as_slice()
    }

    pub fn clone_from(&mut self, source: &Self) {
        self.bytes.clone_from(&source.bytes);
        self.ends.clone_from_offsets(&source.ends);
        self.nulls.clone_from_bits(&source.nulls);
        self.byte_range = source.byte_range.clone();
        self.index = source.index;
    }

    #[inline]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "grouped pointer and SIMD operations share a single verified safety precondition"
    )]
    pub fn push_field(&mut self, field: &[u8], max_offset: usize) {
        let flen = field.len();
        if flen != 0 {
            self.ends.set_all_ascii(false);
        }
        let blen = self.bytes.len();
        let new_blen = blen.checked_add(flen).expect("field byte length overflow");
        assert_offset_bounded(new_blen, max_offset);
        if self.bytes.capacity() - blen < flen {
            Self::grow_bytes(&mut self.bytes, flen);
        }
        #[cfg(test)]
        assert!(new_blen <= self.bytes.capacity(), "field bytes must be reserved before copying");
        // SAFETY: `self.bytes` has spare capacity for `flen` bytes and does not alias `field`.
        unsafe {
            crate::bytes::copy_short_nonoverlapping_scalar(field.as_ptr(), self.bytes.as_mut_ptr().add(blen), flen);
            self.bytes.set_len(new_blen);
        }
        self.ends.push(new_blen);
    }

    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "grouped pointer and SIMD operations share a single verified safety precondition"
    )]
    pub(super) fn try_push_field(&mut self, field: &[u8], max_offset: usize) -> Result<(), FieldOffsetOverflow> {
        let flen = field.len();
        let blen = self.bytes.len();
        let effective_max = max_offset.min(MAX_FIELD_OFFSET);
        let new_blen = blen + flen;
        if new_blen > effective_max {
            return Err(FieldOffsetOverflow {
                offset: new_blen,
                max_offset: effective_max,
            });
        }
        if flen != 0 {
            self.ends.set_all_ascii(false);
        }
        if self.bytes.capacity() - blen < flen {
            Self::grow_bytes(&mut self.bytes, flen);
        }
        #[cfg(test)]
        assert!(new_blen <= self.bytes.capacity(), "field bytes must be reserved before copying");
        // SAFETY: `self.bytes` has spare capacity for `flen` bytes and does not alias `field`.
        unsafe {
            crate::bytes::copy_short_nonoverlapping_scalar(field.as_ptr(), self.bytes.as_mut_ptr().add(blen), flen);
            self.bytes.set_len(new_blen);
        }
        self.ends.push(new_blen);
        Ok(())
    }

    pub(super) fn append_bytes(&mut self, bytes: &[u8]) {
        if !bytes.is_empty() {
            self.ends.set_all_ascii(false);
        }
        self.bytes.extend_from_slice(bytes);
    }

    pub(super) fn try_finish_field(&mut self, max_offset: usize) -> Result<(), FieldOffsetOverflow> {
        let new_blen = self.bytes.len();
        let effective_max = max_offset.min(MAX_FIELD_OFFSET);
        if new_blen > effective_max {
            let committed = self.ends.as_slice().last().copied().unwrap_or(0);
            self.bytes.truncate(committed);
            return Err(FieldOffsetOverflow {
                offset: new_blen,
                max_offset: effective_max,
            });
        }
        self.ends.push(new_blen);
        Ok(())
    }

    pub fn push_null(&mut self, max_offset: usize) {
        assert_offset_bounded(self.bytes.len(), max_offset);
        self.set_null_aware(true);
        let field_index = self.len();
        self.ends.push(self.bytes.len());
        self.set_null_bit(field_index, true);
    }

    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "grouped pointer and SIMD operations share a single verified safety precondition"
    )]
    pub fn set_field(&mut self, index: usize, field: &[u8], max_offset: usize) -> bool {
        if index >= self.len() {
            return false;
        }
        // SAFETY: `index < self.len()` implies slots `index` and `index + 1` are valid.
        let (start, end) = unsafe {
            let ptr = self.ends.raw_ptr().add(index);
            (*ptr, *ptr.add(1))
        };
        let old_len = end - start;
        let new_total = self
            .bytes
            .len()
            .checked_sub(old_len)
            .and_then(|len| len.checked_add(field.len()))
            .expect("field byte length overflow");
        assert_offset_bounded(new_total, max_offset);

        if !field.is_empty() {
            self.ends.set_all_ascii(false);
        }
        self.set_null_bit(index, false);
        let total = self.bytes.len();
        let new_len = field.len();
        if new_len == old_len {
            // SAFETY: `start..end` is within `self.bytes`, has length `new_len`,
            // and cannot alias `field`.
            unsafe {
                crate::bytes::copy_short_nonoverlapping_scalar(field.as_ptr(), self.bytes.as_mut_ptr().add(start), new_len);
            }
            return true;
        }
        // #[gamma::skip(relational.lt_to_le, tag = "equivalent", reason = "the preceding equal-length branch has already returned, so equality cannot reach this comparison")]
        if new_len < old_len {
            let new_end = start + new_len;
            // SAFETY: `start..new_end` is within `self.bytes`, has length `new_len`,
            // and cannot alias `field`.
            unsafe {
                crate::bytes::copy_short_nonoverlapping_scalar(field.as_ptr(), self.bytes.as_mut_ptr().add(start), new_len);
            }
            self.bytes.copy_within(end..total, new_end);
            self.bytes.truncate(new_total);
            let shrink = old_len - new_len;
            let ends = self.ends.as_mut_slice();
            ends[index] = new_end;
            for endpoint in &mut ends[index + 1..] {
                *endpoint = endpoint.wrapping_sub(shrink);
                #[cfg(test)]
                SHIFTED_END_UPDATES.set(SHIFTED_END_UPDATES.get() + 1);
            }
        } else {
            let grow = new_len - old_len;
            let tail = total - end;
            self.bytes.reserve(grow);
            #[cfg(test)]
            {
                assert!(
                    end.checked_add(tail).is_some_and(|src_end| src_end <= self.bytes.len()),
                    "tail copy source range must stay within initialized bytes"
                );
                assert!(
                    end.checked_add(grow)
                        .and_then(|dst_start| dst_start.checked_add(tail))
                        .is_some_and(|dst_end| dst_end <= self.bytes.capacity()),
                    "tail copy destination range must fit within reserved capacity"
                );
            }
            // SAFETY: `reserve(grow)` guarantees space for `new_total = total + grow`
            // bytes. `end + tail == total` and `start + new_len == end + grow`, so
            // shifting the tail right by `grow` and writing `field` at `start`
            // initializes every byte in `0..new_total` without out-of-bounds access.
            unsafe {
                let ptr = self.bytes.as_mut_ptr();
                // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "a zero-length overlapping copy uses in-bounds or one-past pointers, writes nothing, and makes no allocation")]
                if tail != 0 {
                    ptr.add(end).copy_to(ptr.add(end + grow), tail);
                }
                crate::bytes::copy_short_nonoverlapping_scalar(field.as_ptr(), ptr.add(start), new_len);
                self.bytes.set_len(new_total);
            }
            let ends = self.ends.as_mut_slice();
            ends[index] = start + new_len;
            for endpoint in &mut ends[index + 1..] {
                *endpoint = endpoint.wrapping_add(grow);
                #[cfg(test)]
                SHIFTED_END_UPDATES.set(SHIFTED_END_UPDATES.get() + 1);
            }
        }
        true
    }

    #[inline(always)]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "grouped pointer and SIMD operations share a single verified safety precondition"
    )]
    pub fn try_set_field_equal(&mut self, index: usize, field: &[u8]) -> Option<bool> {
        if index >= self.len() {
            return None;
        }
        #[cfg(test)]
        assert!(index < self.len(), "field endpoints must exist");
        // SAFETY: `index < self.len()` implies slots `index` and `index + 1` are valid.
        let (start, end) = unsafe {
            let ptr = self.ends.raw_ptr().add(index);
            (*ptr, *ptr.add(1))
        };
        if field.len() != end - start {
            return Some(false);
        }
        self.ends.set_all_ascii(false);
        // SAFETY: `start..end` is within `self.bytes`, has length `field.len()`,
        // and cannot alias `field`.
        unsafe {
            crate::bytes::copy_short_nonoverlapping_scalar(field.as_ptr(), self.bytes.as_mut_ptr().add(start), field.len());
        }
        self.nulls.set(index, false);
        Some(true)
    }

    pub fn set_null(&mut self, index: usize, max_offset: usize) -> bool {
        if !self.set_field(index, &[], max_offset) {
            return false;
        }
        self.set_null_bit(index, true);
        self.set_null_aware(true);
        true
    }

    #[inline(always)]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    pub fn truncate(&mut self, len: usize) {
        if len >= self.len() {
            return;
        }
        let bytes = if len == 0 { 0 } else { self.ends.as_slice()[len - 1] };
        self.ends.truncate(len);
        self.bytes.truncate(bytes);
        if bytes == 0 {
            self.ends.set_all_ascii(true);
        }
        self.truncate_null_bits(len);
    }

    #[inline(always)]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "grouped pointer and SIMD operations share a single verified safety precondition"
    )]
    pub fn extend_bytes(&mut self, bytes: &[u8]) {
        let flen = bytes.len();
        if flen != 0 {
            self.ends.set_all_ascii(false);
        }
        let blen = self.bytes.len();
        if self.bytes.capacity() - blen < flen {
            Self::grow_bytes(&mut self.bytes, flen);
        }
        #[cfg(test)]
        assert!(
            blen + flen <= self.bytes.capacity(),
            "appended bytes must fit the destination allocation"
        );
        // SAFETY: `self.bytes` has spare capacity for `flen` bytes and does not alias `bytes`.
        unsafe {
            crate::bytes::copy_short_nonoverlapping_scalar(bytes.as_ptr(), self.bytes.as_mut_ptr().add(blen), flen);
            self.bytes.set_len(blen + flen);
        }
    }

    #[cold]
    #[inline(never)]
    fn grow_bytes(bytes: &mut Vec<u8>, additional: usize) {
        let req = if bytes.capacity() == 0 { additional.max(64) } else { additional };
        bytes.reserve(req);
    }

    #[inline(always)]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    pub fn append_field(&mut self, field: &[u8]) {
        self.extend_bytes(field);
        self.finish_field();
    }

    #[inline(always)]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    pub fn append_short_field(&mut self, field: &[u8]) {
        self.append_field(field);
    }

    #[inline(always)]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "grouped pointer and SIMD operations share a single verified safety precondition"
    )]
    pub fn append_empty_fields(&mut self, count: usize) {
        if count == 0 {
            return;
        }
        let end = self.bytes.len();
        self.ends.reserve(count);
        let elen = self.ends.len();
        // SAFETY: `self.ends` has at least `count` spare slots past `elen` and `cap > 0`.
        unsafe {
            let mut dst = self.ends.as_mut_ptr().add(elen);
            // #[gamma::skip(cond.always_false, tag = "equivalent", reason = "for count one the loop writes the same single end offset once; reservation, initialized length, metadata, and all other counts are unchanged")]
            if count == 1 {
                #[cfg(test)]
                assert!(elen < self.ends.capacity(), "an appended end needs a reserved slot");
                dst.write(end);
            } else {
                let stop = dst.add(count);
                while dst < stop {
                    dst.write(end);
                    // #[gamma::skip(stmt.delete_assign, reason = "interrupted campaign: timeout or out of memory")]
                    dst = dst.add(
                        // #[gamma::skip(literal.int_decrement, reason = "interrupted campaign: timeout or out of memory")]
                        1,
                    );
                }
            }
            self.ends.set_len(elen + count);
        }
    }

    #[inline]
    pub fn append_null_field(&mut self) {
        self.set_null_aware(true);
        let field_index = self.len();
        self.ends.push(self.bytes.len());
        self.set_null_bit(field_index, true);
    }

    #[inline]
    pub fn push_byte(&mut self, byte: u8) {
        self.ends.set_all_ascii(false);
        self.bytes.push(byte);
    }

    #[inline]
    pub fn finish_field(&mut self) {
        self.ends.push(self.bytes.len());
    }

    pub fn mark_empty_null_fields(&mut self) {
        debug_assert!(!self.null_aware(), "storage must hold no NULL field yet");
        let len = self.len();
        let ends = self.ends.as_slice();
        // #[gamma::skip(cond.always_false, relational.le_to_lt, tag = "equivalent", reason = "the fallback visits the same fields and writes identical inline NULL bits and awareness; at most INLINE_BITS fields cannot allocate heap NULL storage")]
        if !self.nulls.is_heap() && len <= NullBits::INLINE_BITS {
            let mut mask = 0_usize;
            let mut prev = 0_usize;
            let mut index = 0_usize;
            while index < len {
                // SAFETY: `index < len == ends.len()`.
                let end = unsafe { *ends.get_unchecked(index) };
                if end == prev {
                    mask |= 2_usize << index;
                }
                prev = end;
                // #[gamma::skip(literal.int_decrement, stmt.delete_assign, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
                index += 1;
            }
            if mask != 0 {
                self.nulls.0 = mask;
                self.set_null_aware(true);
            }
            return;
        }
        let mut prev = 0_usize;
        let mut any_null = false;
        for index in 0..len {
            let end = self.ends.as_slice()[index];
            if end == prev {
                any_null = true;
                self.set_null_bit(index, true);
            }
            prev = end;
        }
        if any_null {
            self.set_null_aware(true);
        }
    }

    #[inline]
    pub fn mark_null_fields(&mut self, mut is_null: impl FnMut(&[u8]) -> bool) {
        /// Restores contiguous `RecordStorage` invariants if `is_null` unwinds mid-pass.
        struct MarkNullGuard<'a> {
            storage: &'a mut RecordStorage,
            index: usize,
            source_start: usize,
            destination: usize,
            any_null: bool,
        }

        impl Drop for MarkNullGuard<'_> {
            #[cold]
            #[inline(never)]
            fn drop(&mut self) {
                let len = self.storage.len();
                let original_end = self.storage.ends.as_slice()[len - 1];
                let shift = self.source_start - self.destination;
                if shift != 0 {
                    self.storage.bytes.copy_within(self.source_start..original_end, self.destination);
                    for end in &mut self.storage.ends.as_mut_slice()[self.index..len] {
                        *end -= shift;
                    }
                }
                self.storage.bytes.truncate(original_end - shift);
                if self.any_null {
                    self.storage.set_null_aware(true);
                }
            }
        }

        debug_assert!(!self.null_aware(), "storage must hold no NULL field yet");
        let len = self.len();
        if len == 0 {
            return;
        }
        let mut guard = MarkNullGuard {
            storage: self,
            index: 0,
            source_start: 0,
            destination: 0,
            any_null: false,
        };
        while guard.index < len {
            let index = guard.index;
            let source_start = guard.source_start;
            let source_end = guard.storage.ends.as_slice()[index];
            let field = &guard.storage.bytes[source_start..source_end];
            if is_null(field) {
                guard.any_null = true;
                guard.storage.ends.as_mut_slice()[index] = guard.destination;
                guard.storage.set_null_bit(index, true);
            } else {
                // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "an unmoved non-NULL field only gains an identity copy and an assignment of its existing end; callback order, bytes, flags, and allocations are unchanged")]
                if guard.destination != source_start {
                    guard.storage.bytes.copy_within(source_start..source_end, guard.destination);
                    guard.storage.ends.as_mut_slice()[index] = guard.destination + source_end - source_start;
                }
                guard.destination += source_end - source_start;
            }
            guard.source_start = source_end;
            guard.index = index + 1;
        }
        if guard.any_null {
            guard.storage.set_null_aware(true);
        }
        guard.storage.bytes.truncate(guard.destination);
        core::mem::forget(guard);
    }

    pub fn trim_fields_ascii(&mut self) {
        let mut source_start = 0_usize;
        let first_trimmed = self.ends.as_slice().iter().position(|&source_end| {
            let field = &self.bytes[source_start..source_end];
            if
            // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "starting compaction at an earlier clean field only performs identity copies and preserves field ends, NULL and ASCII metadata, capacities, and allocations")]
            field.first().is_some_and(u8::is_ascii_whitespace) || field.last().is_some_and(u8::is_ascii_whitespace) {
                true
            } else {
                source_start = source_end;
                // #[gamma::skip(literal.bool_flip, tag = "equivalent", reason = "selecting this clean field after advancing source_start preserves its existing bytes and end, then compacts all following fields normally with identical metadata and allocations")]
                false
            }
        });
        let Some(first_trimmed) = first_trimmed else {
            return;
        };
        let mut destination = source_start;
        for end in &mut self.ends.as_mut_slice()[first_trimmed..] {
            let source_end = *end;
            let field = self.bytes[source_start..source_end].trim_ascii_start();
            let trimmed_start = source_end - field.len();
            let trimmed_len = field.trim_ascii_end().len();
            self.bytes.copy_within(trimmed_start..trimmed_start + trimmed_len, destination);
            destination += trimmed_len;
            *end = destination;
            source_start = source_end;
        }
        self.bytes.truncate(destination);
    }

    #[inline(always)]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    pub(crate) fn parts_mut(&mut self) -> (&mut Vec<u8>, &mut EndOffsets) {
        self.ends.set_all_ascii(false);
        if self.ends.capacity() == 0 {
            // #[gamma::skip(literal.int_decrement, literal.int_to_one, literal.int_to_zero, tag = "equivalent", reason = "zero capacity implies zero length; grow clamps all these requests to the same minimum eight slots with the same allocation layout")]
            self.ends.grow(8);
        }
        (&mut self.bytes, &mut self.ends)
    }

    /// Borrow mutable byte and offset buffers without clearing the ASCII
    /// certification bit. Callers must clear `ends.set_all_ascii(false)` on
    /// every exit path that appends bytes not proven ASCII.
    #[cfg(target_arch = "x86_64")]
    #[inline(always)]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    pub(crate) fn parts_mut_preserve_ascii(&mut self) -> (&mut Vec<u8>, &mut EndOffsets) {
        if self.ends.capacity() == 0 {
            self.ends.grow(8);
        }
        (&mut self.bytes, &mut self.ends)
    }
}

#[cfg(test)]
mod tests {
    use alloc::vec::Vec;
    use core::iter::repeat_n;
    use std::panic::{AssertUnwindSafe, catch_unwind};

    use super::RecordStorage;

    #[test]
    fn mark_null_fields_unwind_preserves_compacted_prefix_and_remaining_fields() {
        let mut storage = RecordStorage::new();
        storage.append_field(b"\\N");
        storage.append_field(b"keep");
        storage.append_field(b"panic_here");
        storage.append_field(b"tail");
        let result = catch_unwind(AssertUnwindSafe(|| {
            storage.mark_null_fields(|field| {
                assert!(field != b"panic_here", "injected unwind");
                field == b"\\N"
            });
        }));
        assert!(result.is_err());
        assert!(storage.null_aware());
        assert_eq!(storage.is_null(0), Some(true));
        assert_eq!(
            storage.iter().collect::<Vec<_>>(),
            [b"".as_slice(), b"keep", b"panic_here", b"tail"]
        );

        let mut clean = RecordStorage::new();
        clean.append_field(b"panic_first");
        clean.append_field(b"after");
        let early = catch_unwind(AssertUnwindSafe(|| {
            clean.mark_null_fields(|_| panic!("early unwind before any shift or null"));
        }));
        assert!(early.is_err());
        assert!(!clean.null_aware());
        assert_eq!(clean.iter().collect::<Vec<_>>(), [b"panic_first".as_slice(), b"after"]);
    }

    #[test]
    fn invalid_truncation_preserves_fields_and_null_markers() {
        let mut storage = RecordStorage::new();
        storage.append_field(b"abc");
        storage.push_null(usize::MAX);
        for (fields, bytes) in [(3, 3), (2, 4), (1, 2)] {
            let result = catch_unwind(AssertUnwindSafe(|| {
                storage.truncate_storage(fields, bytes);
            }));
            assert!(result.is_err());
            assert_eq!(storage.iter().collect::<Vec<_>>(), [b"abc".as_slice(), b""]);
            assert_eq!(storage.is_null(1), Some(true));
        }
        storage.truncate_storage(1, 3);
        assert_eq!(storage.iter().collect::<Vec<_>>(), [b"abc"]);
    }

    #[test]
    fn null_and_trim_compaction_preserves_unmoved_and_shifted_fields() {
        let fields: &[&[u8]] = &[b"first", b"\\N", b" \tsecond\t ", b"", b"\\N", b"\xc3\xa9 "];
        let mut storage = RecordStorage::new();
        for field in fields {
            storage.append_field(field);
        }
        storage.mark_null_fields(|field| field == b"\\N");
        storage.trim_fields_ascii();
        let expected: &[&[u8]] = &[b"first", b"", b"second", b"", b"", b"\xc3\xa9"];
        assert_eq!(storage.iter().collect::<Vec<_>>(), expected);
        for index in 0..fields.len() {
            assert_eq!(storage.is_null(index), Some(matches!(index, 1 | 4)));
        }
        storage.trim_fields_ascii();
        assert_eq!(storage.iter().collect::<Vec<_>>(), expected);
    }

    #[test]
    fn unchanged_compaction_keeps_empty_fields_and_ascii_certification() {
        let mut storage = RecordStorage::new();
        for field in [b"".as_slice(), b"first", b"", b"last", b""] {
            storage.append_field(field);
        }
        // SAFETY: all appended test fields are ASCII.
        unsafe { storage.certify_ascii() };
        storage.mark_null_fields(|_| false);
        storage.trim_fields_ascii();
        let expected: &[&[u8]] = &[b"", b"first", b"", b"last", b""];
        assert_eq!(storage.iter().collect::<Vec<_>>(), expected);
        assert!(storage.is_ascii_certified());
        assert!(!storage.null_aware());
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "native and careful suites check capacity thresholds; direct storage tests retain unsafe lifecycle coverage"
    )]
    fn capacity_operations_hit_exact_reclaim_boundaries() {
        const FLOOR: usize = 8 * 1024;

        fn buffer(capacity: usize) -> Vec<u8> {
            let buffer = Vec::with_capacity(capacity);
            assert_eq!(buffer.capacity(), capacity);
            buffer
        }

        let mut reserved = RecordStorage::new();
        reserved.reserve_storage(17, 19);
        assert!(reserved.field_capacity() >= 17);
        assert!(reserved.byte_capacity() >= 19);

        let mut additional = RecordStorage::new();
        additional.reserve(23, 29);
        assert!(additional.field_capacity() >= 23);
        assert!(additional.byte_capacity() >= 29);

        let mut shrink = RecordStorage::with_capacity(1000, 1000);
        shrink.append_field(b"x");
        let old_fields = shrink.field_capacity();
        let old_bytes = shrink.byte_capacity();
        shrink.shrink_to_fit();
        assert!(shrink.field_capacity() <= old_fields);
        assert!(shrink.byte_capacity() <= old_bytes);
        assert!(shrink.field_capacity() >= 1);
        assert!(shrink.byte_capacity() >= 1);

        let mut at_factor = buffer(FLOOR * 4);
        RecordStorage::reclaim_buffer(&mut at_factor);
        assert_eq!(at_factor.capacity(), FLOOR * 4);

        let mut above_factor = buffer(FLOOR * 4 + 1);
        RecordStorage::reclaim_buffer(&mut above_factor);
        assert_eq!(above_factor.capacity(), FLOOR);

        let mut below_three = buffer(FLOOR * 3 + 1);
        RecordStorage::reclaim_buffer(&mut below_three);
        assert_eq!(below_three.capacity(), FLOOR * 3 + 1);

        let mut live_above_floor = buffer(36_001);
        live_above_floor.extend(repeat_n(0, 9_000));
        RecordStorage::reclaim_buffer(&mut live_above_floor);
        assert_eq!(live_above_floor.capacity(), 9_000);

        let mut reclaimed = RecordStorage::with_capacity(36_001, 36_001);
        for _ in 0..9_000 {
            reclaimed.append_field(b"x");
        }
        reclaimed.reclaim();
        assert_eq!(reclaimed.field_capacity(), 9_000);
        assert_eq!(reclaimed.byte_capacity(), 9_000);
    }
}

/// Double-ended iterator over the fields of a [`RecordStorage`].
///
/// `ends` is the window of endpoints not yet yielded and `start` is the
/// offset where the first of them begins, so each step reads one endpoint and
/// never rechecks a bound the storage already guarantees.
#[derive(Clone)]
pub struct FieldIter<'a> {
    bytes: &'a [u8],
    ends: &'a [usize],
    start: usize,
}

impl fmt::Debug for FieldIter<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FieldIter")
            .field("remaining", &self.ends.len())
            .field("bytes_len", &self.bytes.len())
            .finish_non_exhaustive()
    }
}

impl<'a> Iterator for FieldIter<'a> {
    type Item = &'a [u8];

    #[inline(always)]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    fn next(&mut self) -> Option<Self::Item> {
        let (&end, rest) = self.ends.split_first()?;
        debug_assert!(
            self.start <= end && end <= self.bytes.len(),
            "field endpoints must be ordered and within the stored bytes"
        );
        // SAFETY: `ends` and `start` come from one borrowed `RecordStorage`,
        // whose endpoints are ordered and within `bytes`; `start` is the
        // endpoint just before `end`, or zero for the first field.
        let field = unsafe { self.bytes.get_unchecked(self.start..end) };
        self.start = end;
        // #[gamma::skip(stmt.delete_assign, reason = "interrupted campaign: timeout or out of memory")]
        self.ends = rest;
        Some(field)
    }

    fn nth(&mut self, n: usize) -> Option<Self::Item> {
        if let Some(previous) = n.checked_sub(1) {
            let Some(&prev_end) = self.ends.get(previous) else {
                self.ends = &[];
                return None;
            };
            self.start = prev_end;
            self.ends = self.ends.get(n..).unwrap_or_default();
        }
        self.next()
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.ends.len(), Some(self.ends.len()))
    }

    #[inline(always)]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    fn fold<B, F>(self, mut init: B, mut f: F) -> B
    where
        F: FnMut(B, Self::Item) -> B,
    {
        let mut start = self.start;
        let bytes = self.bytes;
        for &end in self.ends {
            debug_assert!(
                start <= end && end <= bytes.len(),
                "field endpoints must be ordered and within the stored bytes"
            );
            // SAFETY: `ends` and `start` come from one borrowed `RecordStorage`,
            // whose endpoints are ordered and within `bytes`.
            let field = unsafe { bytes.get_unchecked(start..end) };
            start = end;
            init = f(init, field);
        }
        init
    }

    fn count(self) -> usize {
        self.ends.len()
    }

    fn last(mut self) -> Option<Self::Item> {
        self.next_back()
    }
}

impl DoubleEndedIterator for FieldIter<'_> {
    #[inline]
    fn next_back(&mut self) -> Option<Self::Item> {
        let (&end, rest) = self.ends.split_last()?;
        let start = rest.last().copied().unwrap_or(self.start);
        debug_assert!(
            start <= end && end <= self.bytes.len(),
            "field endpoints must be ordered and within the stored bytes"
        );
        // SAFETY: as in `next`, the endpoints are ordered and within `bytes`;
        // `start` is the endpoint just before `end`, or the window's own start
        // when `end` is the only endpoint left.
        let field = unsafe { self.bytes.get_unchecked(start..end) };
        self.ends = rest;
        Some(field)
    }
}

impl ExactSizeIterator for FieldIter<'_> {}

impl<'a> IntoIterator for &'a RecordStorage {
    type Item = &'a [u8];
    type IntoIter = FieldIter<'a>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}
