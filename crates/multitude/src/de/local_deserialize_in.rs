// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use allocator_api2::alloc::Allocator;
use serde::de::Deserializer;

use crate::LocalArena;

/// Deserialize a value using storage supplied by a [`LocalArena`].
///
/// Unlike [`serde::Deserialize`], this trait receives the arena instance that
/// must back allocator-aware fields. Implementations should use
/// [`super::LocalDeserializeInSeed`] when recursively deserializing nested
/// values.
///
/// The arena borrow lasts for `'de`. This lets arena-local growable values,
/// including `LocalString` and `LocalVec`, retain their storage directly.
/// Consequently, `LocalDeserializeIn<'de, A>` ties `&'de LocalArena<A>` to the
/// same lifetime as the deserializer input. When temporary input must not keep
/// an arena-backed result alive, decode detached handles such as
/// [`crate::LocalBox`] or [`crate::LocalRc`] instead.
///
/// Local internally tagged, adjacently tagged, and untagged enums buffer their
/// payloads in `LocalTaggedContent<'de>`. This capture uses global-heap `alloc`
/// containers, so it bypasses the local arena's custom allocator and
/// `byte_budget`.
///
/// During untagged replay, Serde type-erases an [`crate::AllocError`] through
/// `D::Error::custom`. Allocation and `byte_budget` failures can therefore look
/// like variant mismatches, be masked, or allow a later non-allocating variant
/// to succeed. Prefer a tagged enum representation when allocation or
/// `byte_budget` errors must propagate.
///
/// # Derive example
///
/// ```
/// # fn main() {
/// # #[cfg(feature = "serde_json")] {
/// use multitude::LocalArena;
/// use multitude::de::LocalDeserializeIn;
/// use multitude::strings::LocalString;
/// use multitude::vec::LocalVec;
///
/// #[derive(LocalDeserializeIn)]
/// struct Batch<'a> {
///     title: LocalString<'a>,
///     values: LocalVec<'a, u64>,
/// }
///
/// let arena = LocalArena::new();
/// let batch: Batch<'_> = arena
///     .deserialize_json(r#"{"title":"local","values":[1,2,3]}"#)
///     .unwrap();
/// assert_eq!(batch.title.as_str(), "local");
/// assert_eq!(batch.values.as_slice(), &[1, 2, 3]);
/// # }
/// # }
/// ```
pub trait LocalDeserializeIn<'de, A: Allocator + Clone>: Sized {
    /// Deserialize `Self`, using arena storage for arena-aware result parts.
    ///
    /// # Errors
    ///
    /// Returns an error from the deserializer when the input is invalid or the
    /// arena cannot satisfy an allocation.
    fn deserialize_in<D>(arena: &'de LocalArena<A>, deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>;
}
