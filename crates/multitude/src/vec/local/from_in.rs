// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! LocalArena-aware [`FromIn`] conversions for [`LocalVec`], mirroring `std`'s
//! `From<&[T]>` / `From<&mut [T]>` / `From<[T; N]>` / `From<alloc::boxed::Box<[T]>>` /
//! `From<Cow<[T]>>` impls.

use alloc::borrow::Cow;
use alloc::boxed::Box as StdBox;

use allocator_api2::alloc::Allocator;

use super::LocalVec;
use crate::{LocalArena, LocalFromIn};

impl<'a, 'b, T: Clone, A: Allocator + Clone> LocalFromIn<'a, &'b [T], A> for LocalVec<'a, T, A> {
    /// Clone each element of `value` into a fresh arena vector. Mirrors
    /// `std`'s `From<&[T]> for LocalVec<T>`.
    fn from_in(value: &'b [T], arena: &'a LocalArena<A>) -> Self {
        Self::from_iter_in(value.iter().cloned(), arena)
    }
}

impl<'a, 'b, T: Clone, A: Allocator + Clone> LocalFromIn<'a, &'b mut [T], A> for LocalVec<'a, T, A> {
    /// Clone each element of `value` into a fresh arena vector. Mirrors
    /// `std`'s `From<&mut [T]> for LocalVec<T>`.
    fn from_in(value: &'b mut [T], arena: &'a LocalArena<A>) -> Self {
        Self::from_iter_in(value.iter().cloned(), arena)
    }
}

impl<'a, T, A: Allocator + Clone, const N: usize> LocalFromIn<'a, [T; N], A> for LocalVec<'a, T, A> {
    /// Move the array's elements into a fresh arena vector. Mirrors `std`'s
    /// `From<[T; N]> for LocalVec<T>`.
    fn from_in(value: [T; N], arena: &'a LocalArena<A>) -> Self {
        Self::from_iter_in(value, arena)
    }
}

impl<'a, T, A: Allocator + Clone> LocalFromIn<'a, StdBox<[T]>, A> for LocalVec<'a, T, A> {
    /// Move the boxed slice's elements into a fresh arena vector. Mirrors
    /// `std`'s `From<alloc::boxed::Box<[T]>> for LocalVec<T>`.
    fn from_in(value: StdBox<[T]>, arena: &'a LocalArena<A>) -> Self {
        Self::from_iter_in(value, arena)
    }
}

impl<'a, 'b, T: Clone, A: Allocator + Clone> LocalFromIn<'a, Cow<'b, [T]>, A> for LocalVec<'a, T, A> {
    /// Build a fresh arena vector from a clone-on-write slice — cloning a
    /// borrowed slice or moving an owned one. Mirrors `std`'s
    /// `From<Cow<[T]>> for LocalVec<T>`.
    fn from_in(value: Cow<'b, [T]>, arena: &'a LocalArena<A>) -> Self {
        match value {
            Cow::Borrowed(s) => Self::from_iter_in(s.iter().cloned(), arena),
            Cow::Owned(v) => Self::from_iter_in(v, arena),
        }
    }
}
