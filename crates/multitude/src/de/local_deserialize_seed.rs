// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use core::marker::PhantomData;

use serde::de::Deserializer;

/// A seed used by the local derive for fields delegated to Serde.
#[doc(hidden)]
#[derive(Debug)]
pub struct LocalDeserializeSeed<T>(PhantomData<fn() -> T>);

impl<T> LocalDeserializeSeed<T> {
    /// Create a stateless Serde seed.
    #[must_use]
    pub const fn new() -> Self {
        Self(PhantomData)
    }
}

impl<T> Default for LocalDeserializeSeed<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<'de, T: serde::Deserialize<'de>> serde::de::DeserializeSeed<'de> for LocalDeserializeSeed<T> {
    type Value = T;

    fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: Deserializer<'de>,
    {
        T::deserialize(deserializer)
    }
}
