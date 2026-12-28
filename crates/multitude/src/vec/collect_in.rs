// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use allocator_api2::alloc::Allocator;

use crate::vec::{FromIteratorIn, LocalFromIteratorIn};
use crate::{Arena, LocalArena};

/// Collects iterators directly into arena-backed collections.
///
/// Blanket-implemented for every `IntoIterator`. Usage typically annotates
/// the result type so the compiler picks the right `C`:
///
/// ```
/// use multitude::Arena;
/// use multitude::vec::{CollectIn, Vec};
///
/// let arena = Arena::new();
/// let v: Vec<u32, _> = (1..=10).collect_in(&arena);
/// assert_eq!(v.len(), 10);
/// ```
///
/// Import this trait explicitly, for example as
/// `use multitude::vec::CollectIn as _;`. [`LocalCollectIn`] defines the same
/// `.collect_in()` method for the local arena family. Glob-importing both
/// families into one scope, such as with `use multitude::vec::*;`, makes
/// `.collect_in()` calls ambiguous (`E0034`).
pub trait CollectIn: IntoIterator + Sized {
    /// Collect this iterator into `C`, allocating into `arena`.
    fn collect_in<'a, A: Allocator + Clone, C: FromIteratorIn<'a, Self::Item, A>>(self, arena: &'a Arena<A>) -> C {
        C::from_iter_in(self, arena)
    }
}

impl<I: IntoIterator + Sized> CollectIn for I {}

/// Collects an iterator into a single-threaded local-arena collection.
///
/// Import this trait explicitly, for example as
/// `use multitude::vec::LocalCollectIn as _;`. [`CollectIn`] defines the same
/// `.collect_in()` method for the shared arena family. Glob-importing both
/// families into one scope, such as with `use multitude::vec::*;`, makes
/// `.collect_in()` calls ambiguous (`E0034`).
pub trait LocalCollectIn: IntoIterator + Sized {
    /// Collects into the return type, allocating in the supplied local arena.
    fn collect_in<'a, A: Allocator + Clone, C: LocalFromIteratorIn<'a, Self::Item, A>>(self, arena: &'a LocalArena<A>) -> C {
        C::from_iter_in(self, arena)
    }
}

impl<I: IntoIterator + Sized> LocalCollectIn for I {}
