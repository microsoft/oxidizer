// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Deserialization capacity helper and the inherent `deserialize_in` methods
//! on the concrete lexicons.

use core::hash::BuildHasher;

use serde::Deserializer;

use super::DeserializeIn;
use crate::LocalLexicon;

/// Turns an untrusted length hint into a safe preallocation count.
///
/// Serde length hints are attacker-controlled: a malicious `serialize_seq`
/// header could claim a huge length to force an enormous upfront allocation
/// (a denial-of-service vector). We therefore cap the preallocated *bytes*, not
/// the element count, so the bound holds regardless of `T`'s size.
pub(crate) fn cautious_capacity<T>(hint: Option<usize>) -> usize {
    // Allow useful preallocation while limiting each speculative allocation from
    // an untrusted hint to 1 MiB.
    const MAX_PREALLOC_BYTES: usize = 1024 * 1024;

    hint.unwrap_or(0).min(MAX_PREALLOC_BYTES / core::mem::size_of::<T>().max(1))
}

impl<S: BuildHasher> LocalLexicon<S> {
    /// Deserialize a value, interning its [`Sym`](crate::Sym) fields.
    ///
    /// This is the interner-aware counterpart to [`serde::Deserialize`]. The
    /// return type `T` must implement [`DeserializeIn`], which the derive macro
    /// provides.
    ///
    /// # Errors
    ///
    /// Returns an error from the deserializer when the input is invalid.
    ///
    /// ```
    /// use internity::LocalLexicon;
    /// use internity::de::DeserializeIn;
    ///
    /// #[derive(DeserializeIn)]
    /// struct Record {
    ///     name: internity::Sym,
    /// }
    ///
    /// # fn main() -> Result<(), serde_json::Error> {
    /// let mut lexicon = LocalLexicon::new();
    /// let record: Record =
    ///     lexicon.deserialize_in(&mut serde_json::Deserializer::from_str(r#"{"name":"a"}"#))?;
    /// assert_eq!(lexicon.resolve(record.name), "a");
    /// # Ok(())
    /// # }
    /// ```
    /// Deserialization is not transactional: strings interned before an error
    /// remain in this lexicon.
    ///
    /// # Panics
    ///
    /// Panics if interning exceeds the lexicon's documented capacity limits.
    pub fn deserialize_in<'de, T, D>(&mut self, deserializer: D) -> Result<T, D::Error>
    where
        T: DeserializeIn<'de, Self>,
        D: Deserializer<'de>,
    {
        T::deserialize_in(self, deserializer)
    }
}

#[cfg(any(test, feature = "std"))]
impl<S: BuildHasher> crate::ThreadedLexicon<S> {
    /// Deserialize a value, interning its [`Sym`](crate::Sym) fields concurrently.
    ///
    /// # Errors
    ///
    /// Returns an error from the deserializer when the input is invalid.
    ///
    /// ```
    /// use internity::de::DeserializeIn;
    /// use internity::{Reader, ThreadedLexicon};
    ///
    /// #[derive(DeserializeIn)]
    /// struct Record {
    ///     name: internity::Sym,
    /// }
    ///
    /// # fn main() -> Result<(), serde_json::Error> {
    /// let lexicon = ThreadedLexicon::new();
    /// let record: Record =
    ///     lexicon.deserialize_in(&mut serde_json::Deserializer::from_str(r#"{"name":"a"}"#))?;
    /// assert_eq!(lexicon.clone().freeze().resolve(record.name), "a");
    /// # Ok(())
    /// # }
    /// ```
    /// Deserialization is not transactional: strings interned before an error
    /// remain in this lexicon.
    ///
    /// # Panics
    ///
    /// Panics if interning exceeds a shard's documented capacity limits.
    pub fn deserialize_in<'de, T, D>(&self, deserializer: D) -> Result<T, D::Error>
    where
        T: DeserializeIn<'de, Self>,
        D: Deserializer<'de>,
    {
        T::deserialize_in(&mut self.clone(), deserializer)
    }
}

#[cfg(test)]
mod gamma_survivor_tests {
    use super::cautious_capacity;

    #[test]
    fn gamma_survivor_zero_sized_capacity_is_bounded_without_dividing_by_zero() {
        assert_eq!(cautious_capacity::<()>(None), 0);
        assert_eq!(cautious_capacity::<()>(Some(7)), 7);
        assert_eq!(cautious_capacity::<()>(Some(usize::MAX)), 1024 * 1024);
        assert_eq!(cautious_capacity::<[u8; 16]>(Some(usize::MAX)), 65536);
    }
}
