// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Internal helpers for macros exported by this crate.
//!
//! This module is a macro-expansion detail. It is not part of the public API
//! and external code must not use it.

use core::ops::Deref;

use allocator_api2::alloc::Allocator;

use crate::strings::{LocalString, String};
#[cfg(any(test, feature = "utf16"))]
use crate::strings::{LocalUtf16String, Utf16String};
use crate::vec::{LocalVec, Vec};
use crate::{Arena, LocalArena};

/// Gives exported macros access to allocation methods without name collisions.
///
/// This trait is an internal macro-expansion detail. It is sealed, is not part
/// of the public API, and must not be used by external code.
pub trait MacroArena<'a>: sealed::Sealed {
    /// Vector type produced for the selected arena family.
    type Vec<T>
    where
        Self: 'a,
        T: 'a;

    /// UTF-8 string type produced for the selected arena family.
    type String;

    /// UTF-16 string type produced for the selected arena family.
    #[cfg(any(test, feature = "utf16"))]
    type Utf16String;

    /// Allocates an empty vector through the selected arena family.
    #[doc(hidden)]
    fn alloc_vec<T>(&'a self) -> Self::Vec<T>
    where
        T: 'a;

    /// Allocates a vector with initial capacity through the selected family.
    #[doc(hidden)]
    fn alloc_vec_with_capacity<T>(&'a self, capacity: usize) -> Self::Vec<T>
    where
        T: 'a;

    /// Allocates a vector filled with repeated elements through the selected family.
    #[doc(hidden)]
    fn alloc_vec_from_elem<T: Clone + 'a>(&'a self, element: T, count: usize) -> Self::Vec<T>;

    /// Allocates an empty UTF-8 string through the selected arena family.
    #[doc(hidden)]
    fn alloc_string(&'a self) -> Self::String;

    /// Allocates an empty UTF-16 string through the selected arena family.
    #[cfg(any(test, feature = "utf16"))]
    #[doc(hidden)]
    fn alloc_utf16_string(&'a self) -> Self::Utf16String;
}

impl<'a, A: Allocator + Clone + 'a> MacroArena<'a> for Arena<A> {
    type Vec<T>
        = Vec<'a, T, A>
    where
        T: 'a;
    type String = String<'a, A>;
    #[cfg(any(test, feature = "utf16"))]
    type Utf16String = Utf16String<'a, A>;

    fn alloc_vec<T>(&'a self) -> Self::Vec<T>
    where
        T: 'a,
    {
        self.alloc_vec()
    }

    fn alloc_vec_with_capacity<T>(&'a self, capacity: usize) -> Self::Vec<T>
    where
        T: 'a,
    {
        // #[gamma::skip(expr.increment, reason = "alloc_vec_with_capacity promises at least the requested capacity")]
        self.alloc_vec_with_capacity(capacity)
    }

    fn alloc_vec_from_elem<T: Clone + 'a>(&'a self, element: T, count: usize) -> Self::Vec<T> {
        // #[gamma::skip(expr.decrement, expr.increment, reason = "The initial capacity is only a performance hint; resize establishes the exact contracted length")]
        let mut values = self.alloc_vec_with_capacity(count);
        values.resize(count, element);
        values
    }

    fn alloc_string(&'a self) -> Self::String {
        self.alloc_string()
    }

    #[cfg(any(test, feature = "utf16"))]
    fn alloc_utf16_string(&'a self) -> Self::Utf16String {
        self.alloc_utf16_string()
    }
}

impl<'a, A: Allocator + Clone + 'a> MacroArena<'a> for LocalArena<A> {
    type Vec<T>
        = LocalVec<'a, T, A>
    where
        T: 'a;
    type String = LocalString<'a, A>;
    #[cfg(any(test, feature = "utf16"))]
    type Utf16String = LocalUtf16String<'a, A>;

    fn alloc_vec<T>(&'a self) -> Self::Vec<T>
    where
        T: 'a,
    {
        self.alloc_vec()
    }

    fn alloc_vec_with_capacity<T>(&'a self, capacity: usize) -> Self::Vec<T>
    where
        T: 'a,
    {
        // #[gamma::skip(expr.increment, reason = "alloc_vec_with_capacity promises at least the requested capacity")]
        self.alloc_vec_with_capacity(capacity)
    }

    fn alloc_vec_from_elem<T: Clone + 'a>(&'a self, element: T, count: usize) -> Self::Vec<T> {
        // #[gamma::skip(expr.increment, reason = "The initial capacity is only a performance hint; resize establishes the exact contracted length")]
        let mut values = self.alloc_vec_with_capacity(count);
        values.resize(count, element);
        values
    }

    fn alloc_string(&'a self) -> Self::String {
        self.alloc_string()
    }

    #[cfg(any(test, feature = "utf16"))]
    fn alloc_utf16_string(&'a self) -> Self::Utf16String {
        self.alloc_utf16_string()
    }
}

impl<'a, T> MacroArena<'a> for T
where
    T: Deref + ?Sized,
    T::Target: MacroArena<'a>,
{
    // Macro dispatch follows the dereference target. Qualified calls prevent a
    // same-named inherent method on the wrapper from selecting a different
    // arena family or allocation operation.
    type Vec<U>
        = <T::Target as MacroArena<'a>>::Vec<U>
    where
        Self: 'a,
        U: 'a;
    type String = <T::Target as MacroArena<'a>>::String;
    #[cfg(any(test, feature = "utf16"))]
    type Utf16String = <T::Target as MacroArena<'a>>::Utf16String;

    fn alloc_vec<U>(&'a self) -> Self::Vec<U>
    where
        U: 'a,
    {
        <T::Target as MacroArena<'a>>::alloc_vec(&**self)
    }

    fn alloc_vec_with_capacity<U>(&'a self, capacity: usize) -> Self::Vec<U>
    where
        U: 'a,
    {
        // #[gamma::skip(expr.increment, reason = "alloc_vec_with_capacity promises at least the requested capacity")]
        <T::Target as MacroArena<'a>>::alloc_vec_with_capacity(&**self, capacity)
    }

    fn alloc_vec_from_elem<U: Clone + 'a>(&'a self, element: U, count: usize) -> Self::Vec<U> {
        <T::Target as MacroArena<'a>>::alloc_vec_from_elem(&**self, element, count)
    }

    fn alloc_string(&'a self) -> Self::String {
        <T::Target as MacroArena<'a>>::alloc_string(&**self)
    }

    #[cfg(any(test, feature = "utf16"))]
    fn alloc_utf16_string(&'a self) -> Self::Utf16String {
        <T::Target as MacroArena<'a>>::alloc_utf16_string(&**self)
    }
}

mod sealed {
    use core::ops::Deref;

    use allocator_api2::alloc::Allocator;

    use crate::{Arena, LocalArena};

    /// Prevents external crates from implementing the internal macro helper.
    pub trait Sealed {}

    impl<A: Allocator + Clone> Sealed for Arena<A> {}
    impl<A: Allocator + Clone> Sealed for LocalArena<A> {}
    impl<T: Deref + ?Sized> Sealed for T where T::Target: Sealed {}
}
