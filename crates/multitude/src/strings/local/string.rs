// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use alloc::borrow::Cow;
use alloc::boxed::Box as StdBox;
use alloc::string::String as StdString;
use core::any::type_name;
use core::borrow::{Borrow, BorrowMut};
use core::cmp::Ordering;
use core::fmt::{self, Debug, Display, Formatter, Write};
use core::hash::{Hash, Hasher};
use core::ops::{Add, AddAssign, Deref, DerefMut, Index, IndexMut, RangeBounds};
use core::slice::SliceIndex;
use core::str;
#[cfg(any(test, feature = "std"))]
use std::ffi::OsStr;
#[cfg(any(test, feature = "std"))]
use std::path::Path;

use allocator_api2::alloc::{Allocator, Global};
#[cfg(any(test, feature = "serde"))]
use serde::ser::{Serialize, Serializer};

use crate::arena::ExpectAlloc;
use crate::strings::string::{next_back_utf8_char, next_utf8_char};
use crate::strings::string_common::{impl_arena_string_common, normalize_range};
use crate::vec::{LocalFromIteratorIn, LocalVec};
use crate::{AllocError, LocalArena, LocalBox, LocalFromIn, LocalRc};

/// A growable, mutable UTF-8 string that lives in an [`LocalArena`].
///
/// # Example
///
/// ```
/// use multitude::LocalArena;
///
/// let arena = LocalArena::new();
/// let mut s = arena.alloc_string();
/// s.push_str("hello, ");
/// s.push_str("world!");
/// assert_eq!(s.as_str(), "hello, world!");
/// let frozen = s.into_boxed_str();
/// assert_eq!(&*frozen, "hello, world!");
/// ```
pub struct LocalString<'a, A: Allocator + Clone = Global> {
    inner: LocalVec<'a, u8, A>,
}

impl<A: Allocator + Clone> Write for LocalString<'_, A> {
    #[allow(
        clippy::map_err_ignore,
        reason = "fmt::Error carries no payload; allocation failure is reported as a formatting failure"
    )]
    fn write_str(&mut self, value: &str) -> fmt::Result {
        self.try_push_str(value).map_err(|_| fmt::Error)
    }

    #[allow(
        clippy::map_err_ignore,
        reason = "fmt::Error carries no payload; allocation failure is reported as a formatting failure"
    )]
    fn write_char(&mut self, value: char) -> fmt::Result {
        self.try_push(value).map_err(|_| fmt::Error)
    }
}

impl<'a, A: Allocator + Clone> LocalString<'a, A> {
    /// Returns a string slice view of this string's contents.
    #[must_use]
    /// ```
    /// use multitude::LocalArena;
    ///
    /// let arena = LocalArena::new();
    /// let mut value = arena.alloc_string();
    /// value.push_str("hello");
    /// assert_eq!(value.as_str(), "hello");
    /// ```
    pub fn as_str(&self) -> &str {
        // SAFETY: safe edits preserve well-formed UTF-8. Unsafe `as_mut_vec`
        // callers must restore it before their exclusive borrow ends.
        unsafe { str::from_utf8_unchecked(self.inner.as_slice()) }
    }

    /// Return the bytes view of this string.
    #[must_use]
    /// ```
    /// use multitude::LocalArena;
    ///
    /// let arena = LocalArena::new();
    /// let mut value = arena.alloc_string();
    /// value.push_str("é");
    /// assert_eq!(value.as_bytes(), "é".as_bytes());
    /// ```
    pub fn as_bytes(&self) -> &[u8] {
        self.inner.as_slice()
    }

    /// Return an exclusive `str` reference to this string.
    ///
    /// Callers must preserve UTF-8 well-formedness; mutating the bytes
    /// in a way that produces invalid UTF-8 is undefined behavior, but
    /// only via the unsafe `str` APIs that allow byte-level edits.
    /// ```
    /// use multitude::LocalArena;
    ///
    /// let arena = LocalArena::new();
    /// let mut value = arena.alloc_string();
    /// value.push_str("rust");
    /// value.as_mut_str().make_ascii_uppercase();
    /// assert_eq!(value.as_str(), "RUST");
    /// ```
    pub fn as_mut_str(&mut self) -> &mut str {
        // SAFETY: `as_str` documents the backing invariant.
        unsafe { str::from_utf8_unchecked_mut(self.inner.as_mut_slice()) }
    }

    /// Construct a `LocalString` containing `s`, copied into `arena`.
    ///
    /// # Panics
    ///
    /// Panics if the backing allocator fails.
    pub(crate) fn from_str_in(s: &str, arena: &'a LocalArena<A>) -> Self {
        let mut out = Self::with_capacity_in(s.len(), arena);
        out.push_str(s);
        out
    }

    /// Fallible variant of [`Self::from_str_in`].
    pub(crate) fn try_from_str_in(s: &str, arena: &'a LocalArena<A>) -> Result<Self, AllocError> {
        let mut out = Self::try_with_capacity_in(s.len(), arena)?;
        // #[gamma::skip(try.propagate_to_unwrap, reason = "The successful preceding capacity reservation covers all s.len bytes, so this push cannot allocate or fail")]
        out.try_push_str(s)?;
        Ok(out)
    }

    /// Remove the last character from the string and return it.
    ///
    /// Returns `None` if the string is empty.
    /// ```
    /// use multitude::LocalArena;
    ///
    /// let arena = LocalArena::new();
    /// let mut value = arena.alloc_string();
    /// value.push_str("a🦀");
    /// assert_eq!(value.pop(), Some('🦀'));
    /// assert_eq!(value.as_str(), "a");
    /// ```
    pub fn pop(&mut self) -> Option<char> {
        let ch = self.as_str().chars().next_back()?;
        let new_len = self.len() - ch.len_utf8();
        self.inner.truncate(new_len);
        Some(ch)
    }

    /// Shorten the string to `new_len` bytes.
    ///
    /// If `new_len >= self.len()`, this has no effect. Capacity is
    /// unchanged.
    ///
    /// # Panics
    ///
    /// Panics if `new_len` is not on a UTF-8 character boundary.
    /// ```
    /// use multitude::LocalArena;
    ///
    /// let arena = LocalArena::new();
    /// let mut value = arena.alloc_string();
    /// value.push_str("rustacean");
    /// value.truncate(4);
    /// assert_eq!(value.as_str(), "rust");
    /// ```
    pub fn truncate(&mut self, new_len: usize) {
        // #[gamma::skip(relational.ge_to_gt, reason = "At equal lengths the end is a character boundary and the inner truncation is a no-op")]
        if new_len >= self.len() {
            return;
        }
        assert!(
            self.as_str().is_char_boundary(new_len),
            "truncate: new_len is not on a char boundary"
        );
        self.inner.truncate(new_len);
    }

    /// Insert a character at byte index `idx`.
    ///
    /// # Panics
    ///
    /// Panics if `idx` is greater than `self.len()` or not on a UTF-8
    /// character boundary, or if the backing allocator fails on growth.
    /// Use [`Self::try_insert`] for a fallible variant.
    /// ```
    /// use multitude::LocalArena;
    ///
    /// let arena = LocalArena::new();
    /// let mut value = arena.alloc_string();
    /// value.push_str("ac");
    /// value.insert(1, 'b');
    /// assert_eq!(value.as_str(), "abc");
    /// ```
    pub fn insert(&mut self, idx: usize, ch: char) {
        self.try_insert(idx, ch).expect_alloc();
    }

    /// Fallible variant of [`Self::insert`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails on growth.
    ///
    /// # Panics
    ///
    /// Panics if `idx` is greater than `self.len()` or not on a UTF-8
    /// character boundary.
    /// ```
    /// # fn main() -> Result<(), multitude::AllocError> {
    /// use multitude::LocalArena;
    ///
    /// let arena = LocalArena::new();
    /// let mut value = arena.alloc_string();
    /// value.try_push_str("ac")?;
    /// value.try_insert(1, 'b')?;
    /// assert_eq!(value.as_str(), "abc");
    /// # Ok(())
    /// # }
    /// ```
    pub fn try_insert(&mut self, idx: usize, ch: char) -> Result<(), AllocError> {
        // #[gamma::skip(literal.int_increment, reason = "encode_utf8 overwrites the entire returned prefix and no uninitialized suffix is used")]
        let mut buf = [0u8; 4];
        let s = ch.encode_utf8(&mut buf);
        self.try_insert_str(idx, s)
    }

    /// Insert a string-like value at byte index `idx`.
    ///
    /// # Panics
    ///
    /// Panics if `idx` is greater than `self.len()`, if `idx` is not
    /// on a UTF-8 character boundary, if the resulting length would
    /// overflow `usize`, or if the backing allocator fails on growth.
    /// Use [`Self::try_insert_str`] for a fallible variant.
    /// ```
    /// use multitude::LocalArena;
    ///
    /// let arena = LocalArena::new();
    /// let mut value = arena.alloc_string();
    /// value.push_str("ad");
    /// value.insert_str(1, "bc");
    /// assert_eq!(value.as_str(), "abcd");
    /// ```
    pub fn insert_str(&mut self, idx: usize, s: impl AsRef<str>) {
        self.try_insert_str(idx, s).expect_alloc();
    }

    /// Fallible variant of [`Self::insert_str`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails on growth, or
    /// if the resulting length would overflow `usize`.
    ///
    /// # Panics
    ///
    /// Panics if `idx` is greater than `self.len()` or if `idx` is not on a
    /// UTF-8 character boundary.
    /// ```
    /// # fn main() -> Result<(), multitude::AllocError> {
    /// use multitude::LocalArena;
    ///
    /// let arena = LocalArena::new();
    /// let mut value = arena.alloc_string();
    /// value.try_push_str("ad")?;
    /// value.try_insert_str(1, "bc")?;
    /// assert_eq!(value.as_str(), "abcd");
    /// # Ok(())
    /// # }
    /// ```
    pub fn try_insert_str(&mut self, idx: usize, s: impl AsRef<str>) -> Result<(), AllocError> {
        let len = self.inner.len();
        assert!(idx <= len, "insertion index out of bounds (was {idx}, len = {len})");
        assert!(self.as_str().is_char_boundary(idx), "insert_str: idx is not on a char boundary");
        let s = s.as_ref().as_bytes();
        let added = s.len();
        // #[gamma::skip(cond.always_false, reason = "Reserving zero, appending an empty slice, and rotating by zero leave the string and its capacity unchanged")]
        if added == 0 {
            return Ok(());
        }
        self.inner.try_reserve(added)?;
        // Append the new bytes at the end (the buffer grew by `added`),
        // then rotate the region [idx..len+added] right by `added` so
        // the layout becomes [prefix ++ bytes ++ old_suffix].
        for &b in s {
            self.inner.push(b);
        }
        let region = &mut self.inner.as_mut_slice()[idx..len + added];
        region.rotate_right(added);
        Ok(())
    }

    /// Remove the character at byte index `idx` and return it.
    ///
    /// # Panics
    ///
    /// Panics if `idx >= self.len()` or `idx` is not on a UTF-8
    /// character boundary.
    /// ```
    /// use multitude::LocalArena;
    ///
    /// let arena = LocalArena::new();
    /// let mut value = arena.alloc_string();
    /// value.push_str("a🦀b");
    /// assert_eq!(value.remove(1), '🦀');
    /// assert_eq!(value.as_str(), "ab");
    /// ```
    pub fn remove(&mut self, idx: usize) -> char {
        let ch = self.as_str()[idx..].chars().next().expect("remove: idx out of bounds");
        let ch_len = ch.len_utf8();
        // Rotate the suffix [idx..len] left by ch_len, then truncate.
        let len = self.inner.len();
        let region = &mut self.inner.as_mut_slice()[idx..len];
        region.rotate_left(ch_len);
        self.inner.truncate(len - ch_len);
        ch
    }

    /// Retain only the characters for which `f` returns `true`, in order.
    ///
    /// # Panic safety
    ///
    /// If `f` panics, the string keeps only characters retained by completed
    /// predicate calls. It removes the triggering character and the unvisited
    /// suffix, and remains valid UTF-8.
    #[expect(
        clippy::missing_panics_doc,
        reason = "the internal `.expect` guards a char-boundary invariant (`idx < len`) and is unreachable; a `# Panics` section would be misleading"
    )]
    /// ```
    /// use multitude::LocalArena;
    ///
    /// let arena = LocalArena::new();
    /// let mut value = arena.alloc_string();
    /// value.push_str("a1b2");
    /// value.retain(char::is_alphabetic);
    /// assert_eq!(value.as_str(), "ab");
    /// ```
    pub fn retain<F: FnMut(char) -> bool>(&mut self, mut f: F) {
        // The guard commits the compacted prefix if `f` unwinds. It keeps only
        // characters retained by completed predicate calls and leaves UTF-8 valid.
        struct Guard<'g, 'a, A: Allocator + Clone> {
            inner: &'g mut LocalVec<'a, u8, A>,
            /// End of the source prefix whose predicates completed.
            idx: usize,
            /// Rejected bytes in that processed prefix; `idx - del_bytes` is
            /// the compacted retained length.
            del_bytes: usize,
        }
        impl<A: Allocator + Clone> Drop for Guard<'_, '_, A> {
            fn drop(&mut self) {
                // `idx - del_bytes` is the compacted retained-prefix length.
                self.inner.truncate(self.idx - self.del_bytes);
            }
        }

        let len = self.inner.len();

        let mut guard = Guard {
            inner: &mut self.inner,
            idx: 0,
            del_bytes: 0,
        };
        while guard.idx < len {
            // SAFETY: `guard.idx` always lands on a UTF-8 char boundary
            // (it advances by whole `char` lengths) and is `< len`, so the
            // tail is valid UTF-8 and has at least one char.
            let ch = unsafe { str::from_utf8_unchecked(&guard.inner.as_slice()[guard.idx..len]) }
                .chars()
                .next()
                .expect("idx < len guarantees a remaining char");
            let ch_len = ch.len_utf8();
            if f(ch) {
                // #[gamma::skip(cond.always_true, relational.gt_to_ge, reason = "With no deleted bytes, copy_within copies the character onto the identical range")]
                if guard.del_bytes > 0 {
                    let dst = guard.idx - guard.del_bytes;
                    guard.inner.as_mut_slice().copy_within(guard.idx..guard.idx + ch_len, dst);
                }
            } else {
                guard.del_bytes += ch_len;
            }
            // #[gamma::skip(assign.add_to_mul, stmt.delete_assign, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
            guard.idx += ch_len;
        }
        // Normal completion: `idx == len`; the guard truncates to
        // `len - del_bytes`, committing the retained bytes.
        drop(guard);
    }

    /// Replace the bytes in `range` with the contents of `replace_with`.
    ///
    /// # Panics
    ///
    /// Panics if the normalized range starts after it ends, either bound is
    /// out of range, a bound is not on a UTF-8 character boundary, the result
    /// length overflows `usize`, or growth fails. Use
    /// [`Self::try_replace_range`] for a fallible variant.
    /// ```
    /// use multitude::LocalArena;
    ///
    /// let arena = LocalArena::new();
    /// let mut value = arena.alloc_string();
    /// value.push_str("hello world");
    /// value.replace_range(6.., "Rust");
    /// assert_eq!(value.as_str(), "hello Rust");
    /// ```
    pub fn replace_range<R: RangeBounds<usize>>(&mut self, range: R, replace_with: impl AsRef<str>) {
        self.try_replace_range(range, replace_with).expect_alloc();
    }

    /// Fallible variant of [`Self::replace_range`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails on growth, or
    /// if the resulting length would overflow `usize`. On error `self` is
    /// left unchanged.
    ///
    /// # Panics
    ///
    /// Panics if the normalized range starts after it ends, either bound is
    /// out of range, or a bound is not on a UTF-8 character boundary.
    /// ```
    /// # fn main() -> Result<(), multitude::AllocError> {
    /// use multitude::LocalArena;
    ///
    /// let arena = LocalArena::new();
    /// let mut value = arena.alloc_string();
    /// value.try_push_str("hello world")?;
    /// value.try_replace_range(6.., "Rust")?;
    /// assert_eq!(value.as_str(), "hello Rust");
    /// # Ok(())
    /// # }
    /// ```
    pub fn try_replace_range<R: RangeBounds<usize>>(&mut self, range: R, replace_with: impl AsRef<str>) -> Result<(), AllocError> {
        let range = normalize_range(range, self.len(), "replace_range");
        let s_ref = self.as_str();
        assert!(
            s_ref.is_char_boundary(range.start),
            "replace_range: start is not on a char boundary"
        );
        assert!(s_ref.is_char_boundary(range.end), "replace_range: end is not on a char boundary");

        let replace_with = replace_with.as_ref();
        self.inner
            .try_replace_range_with_slice(range.start, range.end, replace_with.as_bytes())
    }

    /// Append a single character.
    ///
    /// # Panics
    ///
    /// Panics if the backing allocator fails. Use [`Self::try_push`] for a fallible
    /// variant.
    /// ```
    /// use multitude::LocalArena;
    ///
    /// let arena = LocalArena::new();
    /// let mut value = arena.alloc_string();
    /// value.push('🦀');
    /// assert_eq!(value.as_str(), "🦀");
    /// ```
    pub fn push(&mut self, ch: char) {
        // #[gamma::skip(literal.int_increment, reason = "encode_utf8 overwrites the entire returned prefix and no uninitialized suffix is used")]
        let mut buf = [0u8; 4];
        let s = ch.encode_utf8(&mut buf);
        self.push_str(&*s);
    }

    /// Fallible variant of [`Self::push`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails, or if computing
    /// the required capacity overflows `usize`. Use
    /// [`AllocError::is_allocator_failure`] and
    /// [`AllocError::is_capacity_overflow`] to tell the two apart.
    /// ```
    /// # fn main() -> Result<(), multitude::AllocError> {
    /// use multitude::LocalArena;
    ///
    /// let arena = LocalArena::new();
    /// let mut value = arena.alloc_string();
    /// value.try_push('🦀')?;
    /// assert_eq!(value.as_str(), "🦀");
    /// # Ok(())
    /// # }
    /// ```
    pub fn try_push(&mut self, ch: char) -> Result<(), AllocError> {
        // #[gamma::skip(literal.int_increment, reason = "encode_utf8 overwrites the entire returned prefix and no uninitialized suffix is used")]
        let mut buf = [0u8; 4];
        let s = ch.encode_utf8(&mut buf);
        self.try_push_str(&*s)
    }

    /// Append a string slice.
    ///
    /// # Panics
    ///
    /// Panics if the backing allocator fails. Use [`Self::try_push_str`] for a fallible
    /// variant.
    /// ```
    /// use multitude::LocalArena;
    ///
    /// let arena = LocalArena::new();
    /// let mut value = arena.alloc_string();
    /// value.push_str("hello");
    /// value.push_str(" world");
    /// assert_eq!(value.as_str(), "hello world");
    /// ```
    pub fn push_str(&mut self, s: impl AsRef<str>) {
        self.inner.extend_from_slice(s.as_ref().as_bytes());
    }

    /// Fallible variant of [`Self::push_str`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails, or if computing
    /// the required capacity overflows `usize`. Use
    /// [`AllocError::is_allocator_failure`] and
    /// [`AllocError::is_capacity_overflow`] to tell the two apart.
    /// ```
    /// # fn main() -> Result<(), multitude::AllocError> {
    /// use multitude::LocalArena;
    ///
    /// let arena = LocalArena::new();
    /// let mut value = arena.alloc_string();
    /// value.try_push_str("hello")?;
    /// assert_eq!(value.as_str(), "hello");
    /// # Ok(())
    /// # }
    /// ```
    pub fn try_push_str(&mut self, s: impl AsRef<str>) -> Result<(), AllocError> {
        self.inner.try_extend_from_slice(s.as_ref().as_bytes())
    }

    /// Returns the backing byte vector without copying.
    ///
    /// This mirrors [`std::string::String::into_bytes`].
    #[must_use]
    /// ```
    /// use multitude::LocalArena;
    ///
    /// let arena = LocalArena::new();
    /// let mut value = arena.alloc_string();
    /// value.push_str("hi");
    /// let bytes = value.into_bytes();
    /// assert_eq!(bytes.as_slice(), b"hi");
    /// ```
    pub fn into_bytes(self) -> LocalVec<'a, u8, A> {
        self.inner
    }

    /// Returns an exclusive reference to the underlying byte vector.
    ///
    /// This mirrors [`std::string::String::as_mut_vec`].
    ///
    /// # Safety
    ///
    /// The caller must ensure the bytes remain valid UTF-8 before the
    /// borrow ends; the `LocalString` invariant is otherwise violated.
    /// ```
    /// use multitude::LocalArena;
    ///
    /// let arena = LocalArena::new();
    /// let mut value = arena.alloc_string();
    /// value.push_str("cat");
    /// // SAFETY: replacing ASCII with ASCII preserves valid UTF-8.
    /// unsafe { value.as_mut_vec().as_mut_slice()[0] = b'b' };
    /// assert_eq!(value.as_str(), "bat");
    /// ```
    pub unsafe fn as_mut_vec(&mut self) -> &mut LocalVec<'a, u8, A> {
        &mut self.inner
    }

    /// Split the string in two at byte index `at`, returning the tail.
    ///
    /// Returns `[at, len)` as a new `LocalString` in the same arena and leaves
    /// `[0, at)` in `self`. Mirrors [`std::string::String::split_off`].
    ///
    /// # Panics
    ///
    /// Panics if `at` is not on a `char` boundary, or is past the end. Use
    /// [`Self::try_split_off`] for a fallible variant.
    /// ```
    /// use multitude::LocalArena;
    ///
    /// let arena = LocalArena::new();
    /// let mut value = arena.alloc_string();
    /// value.push_str("hello world");
    /// let tail = value.split_off(5);
    /// assert_eq!(value.as_str(), "hello");
    /// assert_eq!(tail.as_str(), " world");
    /// ```
    #[must_use]
    pub fn split_off(&mut self, at: usize) -> Self {
        self.try_split_off(at).expect_alloc()
    }

    /// Fallible variant of [`Self::split_off`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails. On error `self`
    /// is left unchanged.
    ///
    /// # Panics
    ///
    /// Panics if `at` is not on a `char` boundary, or is past the end.
    /// ```
    /// # fn main() -> Result<(), multitude::AllocError> {
    /// use multitude::LocalArena;
    ///
    /// let arena = LocalArena::new();
    /// let mut value = arena.alloc_string();
    /// value.try_push_str("hello")?;
    /// let tail = value.try_split_off(2)?;
    /// assert_eq!(value.as_str(), "he");
    /// assert_eq!(tail.as_str(), "llo");
    /// # Ok(())
    /// # }
    /// ```
    pub fn try_split_off(&mut self, at: usize) -> Result<Self, AllocError> {
        assert!(
            self.as_str().is_char_boundary(at),
            "LocalString::split_off: `at` is not a char boundary"
        );
        Ok(Self {
            // #[gamma::skip(try.propagate_to_unwrap, reason = "LocalVec splitting shares existing nonempty storage; an empty tail reserves zero capacity and cannot allocate")]
            inner: self.inner.try_split_off(at)?,
        })
    }

    /// Clone the bytes in `src` and append them to the end.
    ///
    /// `src` is a byte-index range into `self`. Mirrors
    /// [`std::string::String::extend_from_within`].
    ///
    /// # Panics
    ///
    /// Panics if the normalized range is reversed, out of bounds, or has a
    /// bound inside a character. Use [`Self::try_extend_from_within`] for a
    /// fallible variant.
    /// ```
    /// use multitude::LocalArena;
    ///
    /// let arena = LocalArena::new();
    /// let mut value = arena.alloc_string();
    /// value.push_str("abc");
    /// value.extend_from_within(1..);
    /// assert_eq!(value.as_str(), "abcbc");
    /// ```
    pub fn extend_from_within<R: RangeBounds<usize>>(&mut self, src: R) {
        self.try_extend_from_within(src).expect_alloc();
    }

    /// Fallible variant of [`Self::extend_from_within`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails while reserving.
    ///
    /// # Panics
    ///
    /// Panics if the normalized range is reversed, out of bounds, or has a
    /// bound inside a character.
    /// ```
    /// # fn main() -> Result<(), multitude::AllocError> {
    /// use multitude::LocalArena;
    ///
    /// let arena = LocalArena::new();
    /// let mut value = arena.alloc_string();
    /// value.try_push_str("abc")?;
    /// value.try_extend_from_within(..2)?;
    /// assert_eq!(value.as_str(), "abcab");
    /// # Ok(())
    /// # }
    /// ```
    pub fn try_extend_from_within<R: RangeBounds<usize>>(&mut self, src: R) -> Result<(), AllocError> {
        // #[gamma::skip(literal.str_to_empty, literal.str_to_xyzzy, reason = "The operation name affects only panic text; the public range and boundary contracts do not prescribe that text")]
        let range = normalize_range(src, self.len(), "extend_from_within");
        let s_ref = self.as_str();
        assert!(
            s_ref.is_char_boundary(range.start),
            "extend_from_within: start is not on a char boundary"
        );
        assert!(
            s_ref.is_char_boundary(range.end),
            "extend_from_within: end is not on a char boundary"
        );
        self.inner.try_extend_from_within(range)
    }

    /// Remove the `char`s in byte range `range`, returning a draining iterator.
    ///
    /// Mirrors [`std::string::String::drain`].
    ///
    /// The string is truncated to the start of the range immediately. The
    /// surviving tail is shifted into place when the returned, double-ended
    /// iterator is dropped; forgetting the iterator prevents that restoration.
    ///
    /// # Panics
    ///
    /// Panics if the normalized range is reversed, out of bounds, or has a
    /// bound inside a character.
    /// ```
    /// use multitude::LocalArena;
    ///
    /// let arena = LocalArena::new();
    /// let mut value = arena.alloc_string();
    /// value.push_str("a🦀b");
    /// let removed: std::string::String = value.drain(1..5).collect();
    /// assert_eq!(removed, "🦀");
    /// assert_eq!(value.as_str(), "ab");
    /// ```
    pub fn drain<R: RangeBounds<usize>>(&mut self, range: R) -> LocalDrain<'_, 'a, A> {
        // #[gamma::skip(literal.str_to_empty, literal.str_to_xyzzy, reason = "The operation name affects only panic text; the public range and boundary contracts do not prescribe that text")]
        let range = normalize_range(range, self.len(), "drain");
        let s_ref = self.as_str();
        assert!(s_ref.is_char_boundary(range.start), "drain: start is not on a char boundary");
        assert!(s_ref.is_char_boundary(range.end), "drain: end is not on a char boundary");
        LocalDrain {
            inner: self.inner.drain(range),
        }
    }

    /// Freezes this builder into an owned, editable
    /// [`LocalBox<str, A>`](crate::LocalBox).
    ///
    /// [`LocalBox::from`] is the trait form. This mirrors
    /// [`std::string::String::into_boxed_str`].
    ///
    /// Generally **O(1)** (reuses the existing storage with no copy), except in
    /// rare edge cases where it falls back to an **O(n)** element move.
    ///
    /// # Panics
    ///
    /// Panics if the underlying allocator fails. Use
    /// [`Self::try_into_boxed_str`] for a fallible variant.
    #[must_use]
    /// ```
    /// use multitude::LocalArena;
    ///
    /// let arena = LocalArena::new();
    /// let mut value = arena.alloc_string();
    /// value.push_str("boxed");
    /// let frozen = value.into_boxed_str();
    /// assert_eq!(&*frozen, "boxed");
    /// ```
    pub fn into_boxed_str(self) -> LocalBox<str, A> {
        self.try_into_boxed_str().expect_alloc()
    }

    /// Fallible variant of [`Self::into_boxed_str`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the underlying allocator fails.
    /// ```
    /// # fn main() -> Result<(), multitude::AllocError> {
    /// use multitude::LocalArena;
    ///
    /// let arena = LocalArena::new();
    /// let mut value = arena.alloc_string();
    /// value.try_push_str("boxed")?;
    /// let frozen = value.try_into_boxed_str()?;
    /// assert_eq!(&*frozen, "boxed");
    /// # Ok(())
    /// # }
    /// ```
    pub fn try_into_boxed_str(self) -> Result<LocalBox<str, A>, AllocError> {
        // Freeze the backing `LocalVec<u8>` (zero-copy when it carries the freeze
        // prefix, else an O(n) move), then retag `[u8] → str`.
        let bytes = core::mem::ManuallyDrop::new(self.inner.try_into_boxed_slice()?);
        // SAFETY: the bytes are valid UTF-8 (`LocalString`'s invariant), and
        // `LocalBox<[u8]>` / `LocalBox<str>` share the identical length-prefixed chunk
        // layout (the `usize` prefix holds the byte length either way). The
        // chunk `+1` transfers from `bytes` (kept from dropping) to the new
        // `LocalBox<str>`; `thin_ptr` keeps chunk-wide provenance.
        Ok(unsafe { LocalBox::<str, A>::from_raw(bytes.thin_ptr()) })
    }

    /// Freeze into a non-atomic [`LocalRc<str, A>`](crate::LocalRc). [`LocalRc::from`] is the
    /// trait form.
    ///
    /// Generally **O(1)** (reuses the existing storage with no copy), except in
    /// rare edge cases where it falls back to an **O(n)** element move.
    ///
    /// # Panics
    ///
    /// Panics if the underlying allocator fails. Use [`Self::try_into_rc_str`]
    /// for a fallible variant.
    #[must_use]
    /// ```
    /// use multitude::LocalArena;
    ///
    /// let arena = LocalArena::new();
    /// let mut value = arena.alloc_string();
    /// value.push_str("local");
    /// let frozen = value.into_rc_str();
    /// assert_eq!(&*frozen, "local");
    /// ```
    pub fn into_rc_str(self) -> LocalRc<str, A> {
        self.try_into_rc_str().expect_alloc()
    }

    /// Fallible variant of [`Self::into_rc_str`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the underlying allocator fails.
    /// ```
    /// # fn main() -> Result<(), multitude::AllocError> {
    /// use multitude::LocalArena;
    ///
    /// let arena = LocalArena::new();
    /// let mut value = arena.alloc_string();
    /// value.try_push_str("local")?;
    /// let frozen = value.try_into_rc_str()?;
    /// assert_eq!(&*frozen, "local");
    /// # Ok(())
    /// # }
    /// ```
    pub fn try_into_rc_str(self) -> Result<LocalRc<str, A>, AllocError> {
        // Freeze the backing `LocalVec<u8>` (zero-copy when it carries the freeze
        // prefix, else an O(n) move), then retag `[u8] → str`.
        let bytes = core::mem::ManuallyDrop::new(self.inner.try_into_rc_slice()?);
        // SAFETY: the bytes are valid UTF-8 (`LocalString`'s invariant), and
        // `LocalRc<[u8]>` / `LocalRc<str>` share the identical chunk layout
        // (strong count + `usize` length prefix + payload). Reservation
        // supplies the valid initialized count, freezing preserves it, and
        // both owners interpret it identically. `thin_ptr` keeps chunk-wide
        // provenance.
        Ok(unsafe { LocalRc::<str, A>::from_raw(bytes.thin_ptr()) })
    }

    /// Consume the string into an arena-lifetime exclusive reference.
    ///
    /// The returned reference does not reclaim the live bytes individually.
    /// The arena can reclaim the storage during its normal reset or teardown.
    ///
    /// **O(1) and allocation-free**: reinterprets the existing UTF-8 buffer
    /// in place.
    #[must_use]
    /// ```
    /// use multitude::LocalArena;
    ///
    /// let arena = LocalArena::new();
    /// let mut value = arena.alloc_string();
    /// value.push_str("rust");
    /// let leaked = value.leak();
    /// leaked.make_ascii_uppercase();
    /// assert_eq!(leaked, "RUST");
    /// ```
    pub fn leak(self) -> &'a mut str {
        let bytes = self.inner.leak();
        // SAFETY: `LocalString` maintains the UTF-8 invariant over its bytes.
        unsafe { str::from_utf8_unchecked_mut(bytes) }
    }
}

impl<'a, A: Allocator + Clone> From<LocalString<'a, A>> for LocalBox<str, A> {
    /// Convert through [`LocalString::into_boxed_str`] into a uniquely owned,
    /// editable box with a fixed byte length.
    fn from(s: LocalString<'a, A>) -> Self {
        s.into_boxed_str()
    }
}

impl<'a, A: Allocator + Clone> From<LocalString<'a, A>> for LocalRc<str, A> {
    /// Convert through [`LocalString::into_rc_str`] into a shared non-atomic string.
    fn from(s: LocalString<'a, A>) -> Self {
        s.into_rc_str()
    }
}

impl<A: Allocator + Clone> Deref for LocalString<'_, A> {
    type Target = str;
    fn deref(&self) -> &str {
        self.as_str()
    }
}

impl<A: Allocator + Clone> DerefMut for LocalString<'_, A> {
    fn deref_mut(&mut self) -> &mut str {
        self.as_mut_str()
    }
}

impl<A: Allocator + Clone> AsRef<str> for LocalString<'_, A> {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl<A: Allocator + Clone> AsMut<str> for LocalString<'_, A> {
    fn as_mut(&mut self) -> &mut str {
        self.as_mut_str()
    }
}

impl<A: Allocator + Clone> Borrow<str> for LocalString<'_, A> {
    fn borrow(&self) -> &str {
        self.as_str()
    }
}

impl<A: Allocator + Clone> BorrowMut<str> for LocalString<'_, A> {
    fn borrow_mut(&mut self) -> &mut str {
        self.as_mut_str()
    }
}

impl<A: Allocator + Clone> Debug for LocalString<'_, A> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        Debug::fmt(self.as_str(), f)
    }
}

impl<A: Allocator + Clone> Display for LocalString<'_, A> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        Display::fmt(self.as_str(), f)
    }
}

impl<A: Allocator + Clone> PartialEq for LocalString<'_, A> {
    fn eq(&self, other: &Self) -> bool {
        self.as_str() == other.as_str()
    }
}

impl_arena_string_common!(LocalString, "UTF-8 bytes", LocalArena, LocalVec);

impl<A: Allocator + Clone> Ord for LocalString<'_, A> {
    fn cmp(&self, other: &Self) -> Ordering {
        self.as_str().cmp(other.as_str())
    }
}

impl<A: Allocator + Clone> Hash for LocalString<'_, A> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.as_str().hash(state);
    }
}

impl<A: Allocator + Clone> PartialEq<str> for LocalString<'_, A> {
    fn eq(&self, other: &str) -> bool {
        self.as_str() == other
    }
}

impl<A: Allocator + Clone> PartialEq<LocalString<'_, A>> for str {
    fn eq(&self, other: &LocalString<'_, A>) -> bool {
        self == other.as_str()
    }
}

impl<A: Allocator + Clone> PartialEq<&str> for LocalString<'_, A> {
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}

impl<A: Allocator + Clone> PartialEq<LocalString<'_, A>> for &str {
    fn eq(&self, other: &LocalString<'_, A>) -> bool {
        *self == other.as_str()
    }
}

impl<A: Allocator + Clone> PartialEq<Cow<'_, str>> for LocalString<'_, A> {
    fn eq(&self, other: &Cow<'_, str>) -> bool {
        self.as_str() == &**other
    }
}

impl<A: Allocator + Clone> PartialEq<LocalString<'_, A>> for Cow<'_, str> {
    fn eq(&self, other: &LocalString<'_, A>) -> bool {
        &**self == other.as_str()
    }
}

impl<A: Allocator + Clone> Clone for LocalString<'_, A> {
    fn clone(&self) -> Self {
        Self::from_str_in(self.as_str(), self.inner.arena())
    }
}

impl<A: Allocator + Clone> Extend<char> for LocalString<'_, A> {
    fn extend<I: IntoIterator<Item = char>>(&mut self, iter: I) {
        let iter = iter.into_iter();
        let (lo, _) = iter.size_hint();
        // #[gamma::skip(stmt.delete_call, reason = "This reservation only reduces reallocations; incremental pushes preserve the resulting string and allocation-failure behavior")]
        self.reserve(lo);
        for ch in iter {
            // #[gamma::skip(literal.int_increment, reason = "encode_utf8 overwrites the entire returned prefix and no uninitialized suffix is used")]
            let mut buf = [0u8; 4];
            let s = ch.encode_utf8(&mut buf);
            self.push_str(s);
        }
    }
}

impl<'a, A: Allocator + Clone> Extend<&'a str> for LocalString<'_, A> {
    fn extend<I: IntoIterator<Item = &'a str>>(&mut self, iter: I) {
        for s in iter {
            self.push_str(s);
        }
    }
}
#[cfg(any(test, feature = "serde"))]
#[cfg_attr(docsrs, doc(cfg(feature = "serde")))]
impl<A: Allocator + Clone> Serialize for LocalString<'_, A> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}
impl<'a, A: Allocator + Clone> LocalFromIteratorIn<'a, char, A> for LocalString<'a, A> {
    fn from_iter_in<I: IntoIterator<Item = char>>(iter: I, arena: &'a LocalArena<A>) -> Self {
        let mut s = Self::new_in(arena);
        s.extend(iter);
        s
    }
}

impl<'a, 'b, A: Allocator + Clone> LocalFromIteratorIn<'a, &'b str, A> for LocalString<'a, A> {
    fn from_iter_in<I: IntoIterator<Item = &'b str>>(iter: I, arena: &'a LocalArena<A>) -> Self {
        let mut s = Self::new_in(arena);
        s.extend(iter);
        s
    }
}

impl<'a, 'b, A: Allocator + Clone> LocalFromIteratorIn<'a, &'b char, A> for LocalString<'a, A> {
    fn from_iter_in<I: IntoIterator<Item = &'b char>>(iter: I, arena: &'a LocalArena<A>) -> Self {
        let mut s = Self::new_in(arena);
        s.extend(iter);
        s
    }
}

impl<'a, A: Allocator + Clone> LocalFromIteratorIn<'a, StdString, A> for LocalString<'a, A> {
    fn from_iter_in<I: IntoIterator<Item = StdString>>(iter: I, arena: &'a LocalArena<A>) -> Self {
        let mut s = Self::new_in(arena);
        s.extend(iter);
        s
    }
}

impl<'a, A: Allocator + Clone> LocalFromIteratorIn<'a, StdBox<str>, A> for LocalString<'a, A> {
    fn from_iter_in<I: IntoIterator<Item = StdBox<str>>>(iter: I, arena: &'a LocalArena<A>) -> Self {
        let mut s = Self::new_in(arena);
        s.extend(iter);
        s
    }
}

impl<'a, 'b, A: Allocator + Clone> LocalFromIteratorIn<'a, Cow<'b, str>, A> for LocalString<'a, A> {
    fn from_iter_in<I: IntoIterator<Item = Cow<'b, str>>>(iter: I, arena: &'a LocalArena<A>) -> Self {
        let mut s = Self::new_in(arena);
        s.extend(iter);
        s
    }
}

impl<I: SliceIndex<str>, A: Allocator + Clone> Index<I> for LocalString<'_, A> {
    type Output = I::Output;
    fn index(&self, index: I) -> &Self::Output {
        Index::index(self.as_str(), index)
    }
}

impl<I: SliceIndex<str>, A: Allocator + Clone> IndexMut<I> for LocalString<'_, A> {
    fn index_mut(&mut self, index: I) -> &mut Self::Output {
        IndexMut::index_mut(self.as_mut_str(), index)
    }
}

impl<A: Allocator + Clone> AsRef<[u8]> for LocalString<'_, A> {
    fn as_ref(&self) -> &[u8] {
        self.as_bytes()
    }
}

#[cfg(any(test, feature = "std"))]
impl<A: Allocator + Clone> AsRef<OsStr> for LocalString<'_, A> {
    fn as_ref(&self) -> &OsStr {
        self.as_str().as_ref()
    }
}

#[cfg(any(test, feature = "std"))]
impl<A: Allocator + Clone> AsRef<Path> for LocalString<'_, A> {
    fn as_ref(&self) -> &Path {
        self.as_str().as_ref()
    }
}

impl<A: Allocator + Clone> Add<&str> for LocalString<'_, A> {
    type Output = Self;
    /// Concatenates a `&str` onto the end of this `LocalString`. Mirrors
    /// `std`'s `Add<&str> for String`.
    fn add(mut self, rhs: &str) -> Self {
        self.push_str(rhs);
        self
    }
}

impl<A: Allocator + Clone> AddAssign<&str> for LocalString<'_, A> {
    fn add_assign(&mut self, rhs: &str) {
        self.push_str(rhs);
    }
}

impl<'b, A: Allocator + Clone> Extend<&'b char> for LocalString<'_, A> {
    fn extend<I: IntoIterator<Item = &'b char>>(&mut self, iter: I) {
        self.extend(iter.into_iter().copied());
    }
}

impl<'b, A: Allocator + Clone> Extend<Cow<'b, str>> for LocalString<'_, A> {
    fn extend<I: IntoIterator<Item = Cow<'b, str>>>(&mut self, iter: I) {
        for s in iter {
            self.push_str(&s);
        }
    }
}

impl<A: Allocator + Clone> Extend<StdString> for LocalString<'_, A> {
    fn extend<I: IntoIterator<Item = StdString>>(&mut self, iter: I) {
        for s in iter {
            self.push_str(&s);
        }
    }
}

impl<A: Allocator + Clone> Extend<StdBox<str>> for LocalString<'_, A> {
    fn extend<I: IntoIterator<Item = StdBox<str>>>(&mut self, iter: I) {
        for s in iter {
            self.push_str(&s);
        }
    }
}

impl<'a, 'b, A: Allocator + Clone> LocalFromIn<'a, &'b str, A> for LocalString<'a, A> {
    /// Copy `value` into a fresh arena string. Mirrors `std`'s `From<&str>`.
    fn from_in(value: &'b str, arena: &'a LocalArena<A>) -> Self {
        Self::from_str_in(value, arena)
    }
}

impl<'a, 'b, A: Allocator + Clone> LocalFromIn<'a, &'b mut str, A> for LocalString<'a, A> {
    /// Copy `value` into a fresh arena string. Mirrors `std`'s `From<&mut str>`.
    fn from_in(value: &'b mut str, arena: &'a LocalArena<A>) -> Self {
        Self::from_str_in(value, arena)
    }
}

impl<'a, A: Allocator + Clone> LocalFromIn<'a, char, A> for LocalString<'a, A> {
    /// Build a one-character arena string. Mirrors `std`'s `From<char>`.
    fn from_in(value: char, arena: &'a LocalArena<A>) -> Self {
        let mut s = Self::new_in(arena);
        s.push(value);
        s
    }
}

impl<'a, 'b, A: Allocator + Clone> LocalFromIn<'a, Cow<'b, str>, A> for LocalString<'a, A> {
    /// Copy a clone-on-write string into the arena. Mirrors `std`'s `From<Cow<str>>`.
    fn from_in(value: Cow<'b, str>, arena: &'a LocalArena<A>) -> Self {
        Self::from_str_in(&value, arena)
    }
}

impl<'a, A: Allocator + Clone> LocalFromIn<'a, StdBox<str>, A> for LocalString<'a, A> {
    /// Copy a boxed string into the arena. Mirrors `std`'s `From<Box<str>>`.
    fn from_in(value: StdBox<str>, arena: &'a LocalArena<A>) -> Self {
        Self::from_str_in(&value, arena)
    }
}

/// A draining iterator over a [`LocalString`] byte range.
///
/// Returned by [`LocalString::drain`], it yields removed [`char`]s from both ends.
/// This is the arena-bound analog of [`std::string::Drain`].
/// ```
/// use multitude::LocalArena;
/// use multitude::strings::LocalDrain;
///
/// let arena = LocalArena::new();
/// let mut value = arena.alloc_string();
/// value.push_str("abc");
/// let mut drain: LocalDrain<'_, '_, _> = value.drain(1..);
/// assert_eq!(drain.next(), Some('b'));
/// ```
pub struct LocalDrain<'d, 'a, A: Allocator + Clone> {
    inner: crate::vec::LocalDrain<'d, 'a, u8, A>,
}

impl<A: Allocator + Clone> fmt::Debug for LocalDrain<'_, '_, A> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let name = type_name::<Self>()
            .split('<')
            .next()
            .expect("type names always contain a base path before generic arguments")
            .rsplit("::")
            .next()
            .expect("type names always contain a final component");
        f.debug_struct(name).finish_non_exhaustive()
    }
}

impl<A: Allocator + Clone> Iterator for LocalDrain<'_, '_, A> {
    type Item = char;

    fn next(&mut self) -> Option<char> {
        next_utf8_char(&mut self.inner)
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        // Each remaining `char` is 1–4 bytes.
        let bytes = self.inner.len();
        (bytes.div_ceil(4), Some(bytes))
    }
}

impl<A: Allocator + Clone> DoubleEndedIterator for LocalDrain<'_, '_, A> {
    fn next_back(&mut self) -> Option<char> {
        next_back_utf8_char(&mut self.inner)
    }
}

impl<A: Allocator + Clone> core::iter::FusedIterator for LocalDrain<'_, '_, A> {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drain_decodes_every_valid_utf8_width() {
        let arena = LocalArena::new();
        let mut text = arena.alloc_string();
        text.push_str("\0\u{7f}\u{80}\u{7ff}\u{800}\u{ffff}\u{10000}\u{10ffff}");
        let expected: StdString = text.chars().collect();
        let actual: StdString = text.drain(..).collect();

        assert_eq!(actual, expected);
        assert!(text.is_empty());
    }

    #[test]
    fn extends_from_characters() {
        let arena = LocalArena::new();
        let mut text = arena.alloc_string();
        text.extend(['a', 'b', 'c', 'd', 'e']);

        assert_eq!(text.as_str(), "abcde");
    }
}
