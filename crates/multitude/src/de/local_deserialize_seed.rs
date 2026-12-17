// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use serde::Deserialize;
use serde::de::Deserializer;

use crate::de::DeserializeSeed;

/// A seed used by the local derive for fields delegated to Serde.
#[doc(hidden)]
#[derive(Debug)]
pub struct LocalDeserializeSeed<T>(DeserializeSeed<T>);

impl<T> LocalDeserializeSeed<T> {
    /// Create a stateless Serde seed.
    #[must_use]
    pub const fn new() -> Self {
        Self(DeserializeSeed::new())
    }
}

impl<T> Default for LocalDeserializeSeed<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<'de, T: Deserialize<'de>> serde::de::DeserializeSeed<'de> for LocalDeserializeSeed<T> {
    type Value = T;

    fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: Deserializer<'de>,
    {
        serde::de::DeserializeSeed::deserialize(self.0, deserializer)
    }
}
