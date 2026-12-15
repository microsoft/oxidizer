// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Ergonomic / string-specific impls for [`LocalRc<str, A>`](crate::LocalRc)
//! and [`LocalBox<str, A>`](crate::LocalBox).
//!
//! Adds inherent `as_str` accessors, comparison with bare `str` / `&str`,
//! the `LocalRc<str> ↔ LocalRc<[u8]>` zero-copy retag, and a string-flavoured
//! `serde::Serialize`. The generic `LocalRc<T>` / `LocalBox<T>` impls already
//! cover `Clone`, `Drop`, `Deref<Target = str>`, `AsRef`, `Borrow`,
//! `Debug`, `Display`, `PartialEq`, `Eq`, `PartialOrd`, `Ord`, `Hash`,
//! `Pointer`, and `Unpin`.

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
    /// Convert an [`LocalRc<str, A>`](crate::LocalRc) into an [`LocalRc<[u8], A>`](crate::LocalRc)
    /// without copying. See [`From<LocalRc<str, A>> for LocalRc<[u8], A>`](crate::LocalRc).
    fn from(s: LocalRc<str, A>) -> Self {
        use core::mem::ManuallyDrop;
        let me = ManuallyDrop::new(s);
        let thin: NonNull<u8> = me.thin_ptr();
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
    /// Convert a [`LocalBox<str, A>`](crate::LocalBox) into a
    /// [`LocalBox<[u8], A>`](crate::LocalBox) without copying — the same UTF-8 bytes,
    /// viewed as `[u8]`. **O(1)**.
    fn from(s: LocalBox<str, A>) -> Self {
        use core::mem::ManuallyDrop;
        let me = ManuallyDrop::new(s);
        let thin: NonNull<u8> = me.thin_ptr();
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
