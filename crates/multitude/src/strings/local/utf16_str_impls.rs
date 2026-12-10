// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! LocalString-specific impls for `LocalRc<Utf16Str>` / `LocalBox<Utf16Str>`.
//!
//! The generic `LocalRc<T>` / `LocalBox<T>` impls already cover `Clone`, `Drop`,
//! `Deref<Target = Utf16Str>` (which in turn derefs to
//! `widestring::Utf16Str`), `AsRef`, `Borrow`, `Debug`, `Display`,
//! `PartialEq`, `Eq`, `PartialOrd`, `Ord`, `Hash`, `Pointer`, `Unpin`, and
//! `DerefMut`/`AsMut` for `LocalBox`. This module adds the parts specific to
//! UTF-16 strings: comparison against a bare `Utf16Str`, the zero-copy retag
//! to `[u16]`, and a string-flavoured `serde::Serialize`.

use core::borrow::{Borrow, BorrowMut};
use core::mem::ManuallyDrop;

use allocator_api2::alloc::Allocator;
use widestring::Utf16Str as WideUtf16Str;

use crate::strings::Utf16Str;
use crate::{LocalRc, LocalBox, LocalRc};

macro_rules! impl_utf16_str_smart_ptr_extras {
    ($Ty:ident) => {
        impl<A: Allocator + Clone> PartialEq<WideUtf16Str> for $Ty<Utf16Str, A> {
                    fn eq(&self, other: &WideUtf16Str) -> bool {
                (**self).as_widestring_utf16_str() == other
            }
        }

        impl<A: Allocator + Clone> PartialEq<&WideUtf16Str> for $Ty<Utf16Str, A> {
                    fn eq(&self, other: &&WideUtf16Str) -> bool {
                (**self).as_widestring_utf16_str() == *other
            }
        }

        // The generic `LocalRc<T>`/`LocalBox<T>` give `AsRef`/`Borrow` over the
        // `Utf16Str` *newtype*; these expose the underlying
        // `widestring::Utf16Str` (e.g. for `HashMap<_, _>` keyed by it).
        impl<A: Allocator + Clone> AsRef<WideUtf16Str> for $Ty<Utf16Str, A> {
                    fn as_ref(&self) -> &WideUtf16Str {
                (**self).as_widestring_utf16_str()
            }
        }

        impl<A: Allocator + Clone> Borrow<WideUtf16Str> for $Ty<Utf16Str, A> {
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

impl_utf16_str_smart_ptr_extras!(LocalRc);
impl_utf16_str_smart_ptr_extras!(LocalBox);
impl_utf16_str_smart_ptr_extras!(LocalRc);

impl<A: Allocator + Clone> AsMut<WideUtf16Str> for LocalBox<Utf16Str, A> {
    fn as_mut(&mut self) -> &mut WideUtf16Str {
        (**self).as_mut_widestring_utf16_str()
    }
}

impl<A: Allocator + Clone> BorrowMut<WideUtf16Str> for LocalBox<Utf16Str, A> {
    fn borrow_mut(&mut self) -> &mut WideUtf16Str {
        (**self).as_mut_widestring_utf16_str()
    }
}

impl<A: Allocator + Clone> From<LocalRc<Utf16Str, A>> for LocalRc<[u16], A> {
    /// Convert an `LocalRc<Utf16Str, A>` into an [`LocalRc<[u16], A>`](crate::LocalRc)
    /// without copying — the same UTF-16 units, viewed as `[u16]`. **O(1)**.
    fn from(s: LocalRc<Utf16Str, A>) -> Self {
        let me = ManuallyDrop::new(s);
        // SAFETY: `Utf16Str` and `[u16]` share layout, metadata (the `usize`
        // element count) and the strong-count prefix; `ManuallyDrop`
        // transfers the chunk `+1` and `thin_ptr` keeps chunk-wide
        // provenance.
        unsafe { Self::from_raw(me.thin_ptr()) }
    }
}

impl<A: Allocator + Clone> From<LocalBox<Utf16Str, A>> for LocalBox<[u16], A> {
    /// Convert a `LocalBox<Utf16Str, A>` into a [`LocalBox<[u16], A>`](crate::LocalBox)
    /// without copying. See [`From<LocalRc<Utf16Str, A>> for LocalRc<[u16], A>`].
    fn from(s: LocalBox<Utf16Str, A>) -> Self {
        let me = ManuallyDrop::new(s);
        // SAFETY: `Utf16Str` and `[u16]` share layout and metadata (the `usize`
        // element count); `LocalBox` carries no strong count. `ManuallyDrop`
        // transfers the chunk `+1` to the new `LocalBox<[u16]>` and `thin_ptr` keeps
        // chunk-wide provenance.
        unsafe { Self::from_raw(me.thin_ptr()) }
    }
}

impl<A: Allocator + Clone> From<LocalRc<Utf16Str, A>> for LocalRc<[u16], A> {
    /// Convert an `LocalRc<Utf16Str, A>` into an [`LocalRc<[u16], A>`](crate::LocalRc)
    /// without copying. See [`From<LocalRc<Utf16Str, A>> for LocalRc<[u16], A>`].
    fn from(s: LocalRc<Utf16Str, A>) -> Self {
        let me = ManuallyDrop::new(s);
        // SAFETY: `Utf16Str` and `[u16]` share layout, metadata (the `usize`
        // element count) and the non-atomic strong-count prefix; `ManuallyDrop`
        // transfers the chunk `+1` to the new `LocalRc<[u16]>` and `thin_ptr` keeps
        // chunk-wide provenance.
        unsafe { Self::from_raw(me.thin_ptr()) }
    }
}
