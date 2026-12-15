// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! UTF-16 conversions and trait implementations for local smart pointers.
//!
//! This module mirrors the shared UTF-16 smart-pointer implementations. It
//! adds comparisons and borrows through `widestring::Utf16Str` and zero-copy
//! conversions from strings to UTF-16 code-unit slices.

use core::borrow::{Borrow, BorrowMut};
use core::mem::ManuallyDrop;

use allocator_api2::alloc::Allocator;
use widestring::Utf16Str as WideUtf16Str;

use crate::strings::Utf16Str;
use crate::{LocalBox, LocalRc};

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
    };
}

impl_utf16_str_smart_ptr_extras!(LocalBox);
impl_utf16_str_smart_ptr_extras!(LocalRc);

impl<A: Allocator + Clone> AsMut<WideUtf16Str> for LocalBox<Utf16Str, A> {
    #[inline]
    fn as_mut(&mut self) -> &mut WideUtf16Str {
        (**self).as_mut_widestring_utf16_str()
    }
}

impl<A: Allocator + Clone> BorrowMut<WideUtf16Str> for LocalBox<Utf16Str, A> {
    #[inline]
    fn borrow_mut(&mut self) -> &mut WideUtf16Str {
        (**self).as_mut_widestring_utf16_str()
    }
}

impl<A: Allocator + Clone> From<LocalBox<Utf16Str, A>> for LocalBox<[u16], A> {
    /// Converts an UTF-16 string handle to a UTF-16 unit slice without copying.
    #[inline]
    fn from(s: LocalBox<Utf16Str, A>) -> Self {
        let me = ManuallyDrop::new(s);
        // SAFETY: `Utf16Str` and `[u16]` have identical layout and metadata.
        // `ManuallyDrop` transfers the owned chunk reference to the result.
        unsafe { Self::from_raw(crate::internal::thin_dst::LocalPayload::new(me.thin_ptr())) }
    }
}

impl<A: Allocator + Clone> From<LocalRc<Utf16Str, A>> for LocalRc<[u16], A> {
    /// Converts an UTF-16 string handle to a UTF-16 unit slice without copying.
    #[inline]
    fn from(s: LocalRc<Utf16Str, A>) -> Self {
        let me = ManuallyDrop::new(s);
        // SAFETY: `Utf16Str` and `[u16]` have identical layout and metadata, and
        // `ManuallyDrop` transfers the non-atomic strong reference.
        unsafe { Self::from_raw(crate::internal::thin_dst::LocalPayload::new(me.thin_ptr())) }
    }
}
