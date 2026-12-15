// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Access, comparison, and conversion implementations for local UTF-8 owners.
//!
//! This module adds accessors, comparisons, and one-way zero-copy conversions
//! from string owners to byte-slice owners. See [`LocalRc`] and [`LocalBox`]
//! for their generic trait implementations.

use core::mem::ManuallyDrop;
use core::ptr::NonNull;

use allocator_api2::alloc::Allocator;

use crate::{LocalBox, LocalRc};

impl<A: Allocator + Clone> LocalRc<str, A> {
    /// Borrow as `&str`. Ergonomic alias for `&**self` (`Deref<Target = str>`).
    /// ```
    /// use multitude::LocalArena;
    ///
    /// let arena = LocalArena::new();
    /// let value = arena.alloc_str_rc("local");
    /// assert_eq!(value.as_str(), "local");
    /// ```
    pub fn as_str(&self) -> &str {
        self
    }
}

impl<A: Allocator + Clone> PartialEq<str> for LocalRc<str, A> {
    fn eq(&self, other: &str) -> bool {
        self.as_str() == other
    }
}

impl<A: Allocator + Clone> PartialEq<&str> for LocalRc<str, A> {
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}

impl<A: Allocator + Clone> From<LocalRc<str, A>> for LocalRc<[u8], A> {
    /// Reuses the string's UTF-8 bytes without copying.
    fn from(s: LocalRc<str, A>) -> Self {
        let s = ManuallyDrop::new(s);
        let thin: NonNull<u8> = s.thin_ptr();
        // SAFETY: `str` and `[u8]` share layout and metadata (the `usize` byte
        // length) and the non-atomic strong-count prefix; `ManuallyDrop`
        // transfers the chunk `+1` to the new `LocalRc<[u8]>` and `thin_ptr` keeps
        // chunk-wide provenance.
        unsafe { Self::from_raw(crate::internal::thin_dst::LocalPayload::new(thin)) }
    }
}

impl<A: Allocator + Clone> LocalBox<str, A> {
    /// Borrow as `&str`. Ergonomic alias for `&**self` (`Deref<Target = str>`).
    /// ```
    /// use multitude::LocalArena;
    ///
    /// let arena = LocalArena::new();
    /// let value = arena.alloc_str_box("owned");
    /// assert_eq!(value.as_str(), "owned");
    /// ```
    pub fn as_str(&self) -> &str {
        self
    }

    /// Borrow as `&mut str`. Ergonomic alias for `&mut **self`
    /// (`DerefMut<Target = str>`).
    /// ```
    /// use multitude::LocalArena;
    ///
    /// let arena = LocalArena::new();
    /// let mut value = arena.alloc_str_box("rust");
    /// value.as_mut_str().make_ascii_uppercase();
    /// assert_eq!(&*value, "RUST");
    /// ```
    pub fn as_mut_str(&mut self) -> &mut str {
        self
    }
}

impl<A: Allocator + Clone> From<LocalBox<str, A>> for LocalBox<[u8], A> {
    /// Reuses the string's UTF-8 bytes without copying. **O(1)**.
    fn from(s: LocalBox<str, A>) -> Self {
        let s = ManuallyDrop::new(s);
        let thin: NonNull<u8> = s.thin_ptr();
        // SAFETY: `str` and `[u8]` share layout and metadata (the `usize` byte
        // length); `LocalBox` carries no strong count. `ManuallyDrop` transfers the
        // chunk `+1` to the new `LocalBox<[u8]>` and `thin_ptr` keeps chunk-wide
        // provenance.
        unsafe { Self::from_raw(crate::internal::thin_dst::LocalPayload::new(thin)) }
    }
}

impl<A: Allocator + Clone> PartialEq<str> for LocalBox<str, A> {
    fn eq(&self, other: &str) -> bool {
        self.as_str() == other
    }
}

impl<A: Allocator + Clone> PartialEq<&str> for LocalBox<str, A> {
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}
