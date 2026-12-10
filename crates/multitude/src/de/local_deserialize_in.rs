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
pub trait LocalDeserializeIn<'de, A: Allocator + Clone>: Sized {
    /// Deserialize `Self`, allocating owned storage from `arena`.
    ///
    /// # Errors
    ///
    /// Returns an error from the deserializer when the input is invalid or the
    /// arena cannot satisfy an allocation.
    fn deserialize_in<D>(arena: &'de LocalArena<A>, deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>;
}
