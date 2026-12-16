// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Access, comparison, serialization, and conversion implementations for
//! arena-backed UTF-8 string owners.
//!
//! This adds accessors, comparisons, one-way zero-copy string-to-byte-slice
//! conversions, and UTF-8 serialization. Generic smart-pointer impls already
//! cover `Clone`, `Drop`, `Deref<Target = str>`, `AsRef`, `Borrow`,
//! `Debug`, `Display`, `PartialEq`, `Eq`, `PartialOrd`, `Ord`, `Hash`,
//! `Pointer`, and `Unpin`.

use core::mem::ManuallyDrop;
use core::ptr::NonNull;

use allocator_api2::alloc::Allocator;
#[cfg(any(test, feature = "serde"))]
use serde::{Serialize, Serializer};

use crate::{Arc, Box, Rc};

impl<A: Allocator + Clone> Arc<str, A> {
    /// Borrow as `&str`. Ergonomic alias for `&**self` (`Deref<Target = str>`).
    #[must_use]
    #[inline]
    /// ```
    /// use multitude::Arena;
    ///
    /// let arena = Arena::new();
    /// let value = arena.alloc_str_arc("shared");
    /// assert_eq!(value.as_str(), "shared");
    /// ```
    pub fn as_str(&self) -> &str {
        self
    }
}

impl<A: Allocator + Clone> PartialEq<str> for Arc<str, A> {
    #[inline]
    fn eq(&self, other: &str) -> bool {
        self.as_str() == other
    }
}

impl<A: Allocator + Clone> PartialEq<&str> for Arc<str, A> {
    #[inline]
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}

#[cfg(any(test, feature = "serde"))]
#[cfg_attr(docsrs, doc(cfg(feature = "serde")))]
impl<A: Allocator + Clone> Serialize for Arc<str, A> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<A: Allocator + Clone> From<Arc<str, A>> for Arc<[u8], A> {
    /// Reuses the string payload as UTF-8 bytes without copying. **O(1)**.
    #[inline]
    fn from(s: Arc<str, A>) -> Self {
        let s = ManuallyDrop::new(s);
        // Use the raw chunk pointer rather than `s.as_str().as_ptr()`:
        // the `&str` Deref would narrow the borrow-stack tag and break
        // the new `Arc<[u8]>`'s chunk-header recovery on drop.
        let thin: NonNull<u8> = s.thin_ptr();
        // SAFETY: `thin` carries chunk-wide provenance, the stored byte length
        // becomes the `Arc<[u8]>` metadata, and `ManuallyDrop` transfers the
        // chunk reference.
        unsafe { Self::from_raw(thin) }
    }
}

impl<A: Allocator + Clone> Rc<str, A> {
    /// Borrow as `&str`. Ergonomic alias for `&**self` (`Deref<Target = str>`).
    #[must_use]
    #[inline]
    /// ```
    /// use multitude::Arena;
    ///
    /// let arena = Arena::new();
    /// let value = arena.alloc_str_rc("local");
    /// assert_eq!(value.as_str(), "local");
    /// ```
    pub fn as_str(&self) -> &str {
        self
    }
}

impl<A: Allocator + Clone> PartialEq<str> for Rc<str, A> {
    #[inline]
    fn eq(&self, other: &str) -> bool {
        self.as_str() == other
    }
}

impl<A: Allocator + Clone> PartialEq<&str> for Rc<str, A> {
    #[inline]
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}

#[cfg(any(test, feature = "serde"))]
#[cfg_attr(docsrs, doc(cfg(feature = "serde")))]
impl<A: Allocator + Clone> Serialize for Rc<str, A> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<A: Allocator + Clone> From<Rc<str, A>> for Rc<[u8], A> {
    /// Reuses the string payload as UTF-8 bytes without copying.
    #[inline]
    fn from(s: Rc<str, A>) -> Self {
        let s = ManuallyDrop::new(s);
        let thin: NonNull<u8> = s.thin_ptr();
        // SAFETY: `str` and `[u8]` share layout and metadata (the `usize` byte
        // length) and the non-atomic strong-count prefix; `ManuallyDrop`
        // transfers the chunk `+1` to the new `Rc<[u8]>` and `thin_ptr` keeps
        // chunk-wide provenance.
        unsafe { Self::from_raw(thin) }
    }
}

impl<A: Allocator + Clone> Box<str, A> {
    /// Borrow as `&str`. Ergonomic alias for `&**self` (`Deref<Target = str>`).
    #[must_use]
    #[inline]
    /// ```
    /// use multitude::Arena;
    ///
    /// let arena = Arena::new();
    /// let value = arena.alloc_str_box("owned");
    /// assert_eq!(value.as_str(), "owned");
    /// ```
    pub fn as_str(&self) -> &str {
        self
    }

    /// Borrow as `&mut str`. Ergonomic alias for `&mut **self`
    /// (`DerefMut<Target = str>`).
    #[must_use]
    #[inline]
    /// ```
    /// use multitude::Arena;
    ///
    /// let arena = Arena::new();
    /// let mut value = arena.alloc_str_box("rust");
    /// value.as_mut_str().make_ascii_uppercase();
    /// assert_eq!(&*value, "RUST");
    /// ```
    pub fn as_mut_str(&mut self) -> &mut str {
        self
    }
}

impl<A: Allocator + Clone> From<Box<str, A>> for Box<[u8], A> {
    /// Reuses the boxed string payload as UTF-8 bytes without copying. **O(1)**.
    #[inline]
    fn from(s: Box<str, A>) -> Self {
        let s = ManuallyDrop::new(s);
        let thin: NonNull<u8> = s.thin_ptr();
        // SAFETY: `str` and `[u8]` share layout and metadata (the `usize` byte
        // length); `Box` carries no strong count. `ManuallyDrop` transfers the
        // chunk `+1` to the new `Box<[u8]>` and `thin_ptr` keeps chunk-wide
        // provenance.
        unsafe { Self::from_raw(thin) }
    }
}

impl<A: Allocator + Clone> PartialEq<str> for Box<str, A> {
    #[inline]
    fn eq(&self, other: &str) -> bool {
        self.as_str() == other
    }
}

impl<A: Allocator + Clone> PartialEq<&str> for Box<str, A> {
    #[inline]
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}

#[cfg(any(test, feature = "serde"))]
#[cfg_attr(docsrs, doc(cfg(feature = "serde")))]
impl<A: Allocator + Clone> Serialize for Box<str, A> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}
