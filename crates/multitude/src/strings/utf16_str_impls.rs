// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Access, comparison, serialization, and conversion implementations for
//! arena-backed UTF-16 string owners.
//!
//! The generic `Arc<T>` / `Box<T>` impls already cover `Clone`, `Drop`,
//! `Deref<Target = Utf16Str>` (which in turn derefs to
//! `widestring::Utf16Str`), `AsRef`, `Borrow`, `Debug`, `Display`,
//! `PartialEq`, `Eq`, `PartialOrd`, `Ord`, `Hash`, `Pointer`, `Unpin`, and
//! `DerefMut`/`AsMut` for `Box`. This module adds the parts specific to
//! UTF-16 strings: comparison against a bare `Utf16Str`, the zero-copy retag
//! to `[u16]`, and a string-flavoured `serde::Serialize`.

use core::borrow::{Borrow, BorrowMut};
use core::mem::ManuallyDrop;

use allocator_api2::alloc::Allocator;
use widestring::Utf16Str as WideUtf16Str;

use super::Utf16Str;
use crate::{Arc, Box, Rc};

macro_rules! impl_utf16_str_smart_ptr_extras {
    ($Ty:ident) => {
        impl<A: Allocator + Clone> PartialEq<WideUtf16Str> for $Ty<Utf16Str, A> {
            #[inline]
            fn eq(&self, other: &WideUtf16Str) -> bool {
                (**self).as_widestring_utf16_str() == other
            }
        }

        impl<A: Allocator + Clone> PartialEq<&WideUtf16Str> for $Ty<Utf16Str, A> {
            #[inline]
            fn eq(&self, other: &&WideUtf16Str) -> bool {
                (**self).as_widestring_utf16_str() == *other
            }
        }

        // The generic `Arc<T>`/`Box<T>` give `AsRef`/`Borrow` over the
        // `Utf16Str` *newtype*; these expose the underlying
        // `widestring::Utf16Str` (e.g. for `HashMap<_, _>` keyed by it).
        impl<A: Allocator + Clone> AsRef<WideUtf16Str> for $Ty<Utf16Str, A> {
            #[inline]
            fn as_ref(&self) -> &WideUtf16Str {
                (**self).as_widestring_utf16_str()
            }
        }

        impl<A: Allocator + Clone> Borrow<WideUtf16Str> for $Ty<Utf16Str, A> {
            #[inline]
            fn borrow(&self) -> &WideUtf16Str {
                (**self).as_widestring_utf16_str()
            }
        }

        #[cfg(any(test, feature = "serde"))]
        #[cfg_attr(docsrs, doc(cfg(feature = "serde")))]
        impl<A: Allocator + Clone> serde::ser::Serialize for $Ty<Utf16Str, A> {
            fn serialize<S: serde::ser::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.collect_str((**self).as_widestring_utf16_str())
            }
        }
    };
}

impl_utf16_str_smart_ptr_extras!(Arc);
impl_utf16_str_smart_ptr_extras!(Box);
impl_utf16_str_smart_ptr_extras!(Rc);

impl<A: Allocator + Clone> AsMut<WideUtf16Str> for Box<Utf16Str, A> {
    #[inline]
    fn as_mut(&mut self) -> &mut WideUtf16Str {
        (**self).as_mut_widestring_utf16_str()
    }
}

impl<A: Allocator + Clone> BorrowMut<WideUtf16Str> for Box<Utf16Str, A> {
    #[inline]
    fn borrow_mut(&mut self) -> &mut WideUtf16Str {
        (**self).as_mut_widestring_utf16_str()
    }
}

impl<A: Allocator + Clone> From<Arc<Utf16Str, A>> for Arc<[u16], A> {
    /// Convert an `Arc<Utf16Str, A>` into an [`Arc<[u16], A>`](crate::Arc)
    /// without copying — the same UTF-16 units, viewed as `[u16]`. **O(1)**.
    #[inline]
    fn from(s: Arc<Utf16Str, A>) -> Self {
        let s = ManuallyDrop::new(s);
        // SAFETY: `Utf16Str` and `[u16]` share layout, metadata (the `usize`
        // element count) and the strong-count prefix; `ManuallyDrop`
        // transfers the chunk `+1` and `thin_ptr` keeps chunk-wide
        // provenance.
        unsafe { Self::from_raw(s.thin_ptr()) }
    }
}

impl<A: Allocator + Clone> From<Box<Utf16Str, A>> for Box<[u16], A> {
    /// Convert a `Box<Utf16Str, A>` into a [`Box<[u16], A>`](crate::Box)
    /// without copying. See [`From<Arc<Utf16Str, A>> for Arc<[u16], A>`].
    #[inline]
    fn from(s: Box<Utf16Str, A>) -> Self {
        let s = ManuallyDrop::new(s);
        // SAFETY: `Utf16Str` and `[u16]` share layout and metadata (the `usize`
        // element count); `Box` carries no strong count. `ManuallyDrop`
        // transfers the chunk `+1` to the new `Box<[u16]>` and `thin_ptr` keeps
        // chunk-wide provenance.
        unsafe { Self::from_raw(s.thin_ptr()) }
    }
}

impl<A: Allocator + Clone> From<Rc<Utf16Str, A>> for Rc<[u16], A> {
    /// Convert an `Rc<Utf16Str, A>` into an [`Rc<[u16], A>`](crate::Rc)
    /// without copying. See [`From<Arc<Utf16Str, A>> for Arc<[u16], A>`].
    #[inline]
    fn from(s: Rc<Utf16Str, A>) -> Self {
        let s = ManuallyDrop::new(s);
        // SAFETY: `Utf16Str` and `[u16]` share layout, metadata (the `usize`
        // element count) and the non-atomic strong-count prefix; `ManuallyDrop`
        // transfers the chunk `+1` to the new `Rc<[u16]>` and `thin_ptr` keeps
        // chunk-wide provenance.
        unsafe { Self::from_raw(s.thin_ptr()) }
    }
}
