// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Deserialization into existing growable arena buffers.

use core::fmt;

use allocator_api2::alloc::Allocator;
use serde::de::{DeserializeSeed, Deserializer, Error as _, SeqAccess, Visitor};

#[cfg(any(test, feature = "serde_json"))]
use crate::de::LimitExceeded;
use crate::de::limits::deserialize_seed_with_limits;
#[cfg(any(test, feature = "serde_json"))]
use crate::de::limits::deserialize_seed_with_limits_detailed;
use crate::de::{DeserializationLimits, LocalDeserializeIn, LocalDeserializeInSeed};
use crate::strings::LocalString;
use crate::vec::LocalVec;

struct LocalReuseSeed<'values, 'arena, T, A: Allocator + Clone> {
    values: &'values mut LocalVec<'arena, T, A>,
}

impl<'de, 'arena, T, A> DeserializeSeed<'de> for LocalReuseSeed<'_, 'arena, T, A>
where
    'arena: 'de,
    T: LocalDeserializeIn<'de, A>,
    A: Allocator + Clone,
{
    type Value = ();

    fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: Deserializer<'de>,
    {
        self.values.deserialize_reusing(deserializer)
    }
}

impl<A: Allocator + Clone> LocalString<'_, A> {
    /// Replaces this string from a deserializer while retaining reusable
    /// capacity.
    ///
    /// The string is cleared before reading input. If deserialization fails,
    /// it is cleared again before the error is returned, retaining its
    /// allocation for another attempt.
    ///
    /// ```
    /// use multitude::LocalArena;
    /// use serde::de::value::{Error, StrDeserializer};
    ///
    /// # fn main() -> Result<(), Error> {
    /// let arena = LocalArena::new();
    /// let mut text = arena.alloc_string_with_capacity(32);
    /// text.deserialize_reusing(StrDeserializer::new("replacement"))?;
    /// assert_eq!(text.as_str(), "replacement");
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// # Errors
    ///
    /// Returns an error from the deserializer for invalid input or allocation
    /// failure.
    pub fn deserialize_reusing<'de, D>(&mut self, deserializer: D) -> Result<(), D::Error>
    where
        D: Deserializer<'de>,
    {
        struct StringVisitor<'a, 'arena, A: Allocator + Clone>(&'a mut LocalString<'arena, A>);

        impl<'de, A: Allocator + Clone> Visitor<'de> for StringVisitor<'_, '_, A> {
            type Value = ();

            // #[gamma::skip(fn_value.ok_default, literal.str_to_empty, literal.str_to_xyzzy, reason = "The reuse API requires a string regardless of the advisory Serde expectation wording")]
            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a string")
            }

            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Self::Value, E> {
                self.0.try_push_str(v).map_err(E::custom)
            }

            fn visit_borrowed_str<E: serde::de::Error>(self, v: &'de str) -> Result<Self::Value, E> {
                self.visit_str(v)
            }

            fn visit_string<E: serde::de::Error>(self, v: alloc::string::String) -> Result<Self::Value, E> {
                self.visit_str(&v)
            }
        }

        self.clear();
        let result = deserializer.deserialize_str(StringVisitor(self));
        if result.is_err() {
            self.clear();
        }
        result
    }
}

impl<'arena, T, A: Allocator + Clone> LocalVec<'arena, T, A> {
    /// Replaces this vector from a deserializer while retaining reusable
    /// capacity.
    ///
    /// The vector is cleared before reading input. If deserialization fails,
    /// it remains valid but may contain a partially deserialized prefix.
    ///
    /// ```
    /// use multitude::LocalArena;
    /// use serde::de::value::{Error, SeqDeserializer};
    ///
    /// # fn main() -> Result<(), Error> {
    /// let arena = LocalArena::new();
    /// let mut values: multitude::vec::LocalVec<'_, u64> = arena.alloc_vec_with_capacity(4);
    /// values.deserialize_reusing(SeqDeserializer::new([1_u64, 2, 3].into_iter()))?;
    /// assert_eq!(values.as_slice(), &[1_u64, 2, 3]);
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// # Errors
    ///
    /// Returns an error from the deserializer for invalid input or allocation
    /// failure.
    pub fn deserialize_reusing<'de, D>(&mut self, deserializer: D) -> Result<(), D::Error>
    where
        'arena: 'de,
        T: LocalDeserializeIn<'de, A>,
        D: Deserializer<'de>,
    {
        struct VecVisitor<'a, 'arena, T, A: Allocator + Clone> {
            values: &'a mut LocalVec<'arena, T, A>,
            arena: &'arena crate::LocalArena<A>,
        }

        impl<'de, 'arena, T, A> Visitor<'de> for VecVisitor<'_, 'arena, T, A>
        where
            'arena: 'de,
            T: LocalDeserializeIn<'de, A>,
            A: Allocator + Clone,
        {
            type Value = ();

            // #[gamma::skip(fn_value.ok_default, literal.str_to_empty, literal.str_to_xyzzy, reason = "The reuse API requires a sequence regardless of the advisory Serde expectation wording")]
            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a sequence")
            }

            fn visit_seq<S>(self, mut seq: S) -> Result<Self::Value, S::Error>
            where
                S: SeqAccess<'de>,
            {
                if let Some(additional) = seq.size_hint() {
                    self.values.try_reserve(additional).map_err(S::Error::custom)?;
                }
                while let Some(value) = seq.next_element_seed(LocalDeserializeInSeed::<T, A>::new(self.arena))? {
                    self.values.try_push(value).map_err(S::Error::custom)?;
                }
                Ok(())
            }
        }

        let arena = self.arena();
        self.clear();
        deserializer.deserialize_seq(VecVisitor { values: self, arena })
    }

    /// Replace this vector from a deserializer, reusing capacity within limits.
    ///
    /// As with [`Self::deserialize_reusing`], the vector is cleared first and
    /// remains valid but may contain a partial prefix if deserialization
    /// fails.
    ///
    /// # Errors
    ///
    /// Returns an error from the deserializer for invalid input, allocation
    /// failure, or a limit violation.
    pub fn deserialize_reusing_with_limits<'de, D>(&mut self, deserializer: D, limits: DeserializationLimits) -> Result<(), D::Error>
    where
        'arena: 'de,
        T: LocalDeserializeIn<'de, A>,
        D: Deserializer<'de>,
    {
        deserialize_seed_with_limits(deserializer, LocalReuseSeed { values: self }, limits)
    }

    #[cfg(any(test, feature = "serde_json"))]
    pub(super) fn deserialize_reusing_with_limits_detailed<'de, D>(
        &mut self,
        deserializer: D,
        limits: DeserializationLimits,
    ) -> (Result<(), D::Error>, Option<LimitExceeded>)
    where
        'arena: 'de,
        T: LocalDeserializeIn<'de, A>,
        D: Deserializer<'de>,
    {
        deserialize_seed_with_limits_detailed(deserializer, LocalReuseSeed { values: self }, limits)
    }
}
