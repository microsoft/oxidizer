// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use core::marker::PhantomData;

use allocator_api2::alloc::Allocator;
use serde::de::Deserializer;

use super::LocalDeserializeIn;
use crate::LocalArena;

/// A Serde seed that propagates a [`LocalArena`] to a local arena-aware value.
#[derive(Debug)]
pub struct LocalDeserializeInSeed<'a, T, A: Allocator + Clone> {
    arena: &'a LocalArena<A>,
    marker: PhantomData<fn() -> T>,
}

impl<'a, T, A: Allocator + Clone> LocalDeserializeInSeed<'a, T, A> {
    /// Create a seed for decoding nested values in the same arena.
    #[must_use]
    pub const fn new(arena: &'a LocalArena<A>) -> Self {
        Self {
            arena,
            marker: PhantomData,
        }
    }
}

impl<'de, T, A> serde::de::DeserializeSeed<'de> for LocalDeserializeInSeed<'de, T, A>
where
    T: LocalDeserializeIn<'de, A>,
    A: Allocator + Clone,
{
    type Value = T;

    fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: Deserializer<'de>,
    {
        T::deserialize_in(self.arena, deserializer)
    }
}
