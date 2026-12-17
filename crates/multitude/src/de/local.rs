// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Format-independent deserialization implementations for [`LocalArena`].

#![expect(
    clippy::renamed_function_params,
    reason = "Serde visitor parameter names describe the value being decoded"
)]

use core::fmt;
use core::marker::PhantomData;

use allocator_api2::alloc::Allocator;
use serde::Deserialize;
use serde::de::{self, DeserializeSeed as _, Deserializer, Error as _, SeqAccess, Visitor};

use crate::de::{DeserializationLimits, LocalDeserializeIn, LocalDeserializeInSeed};
use crate::vec::LocalVec;
use crate::{LocalArena, LocalBox, LocalCow, LocalRc, SmartPointerPointee};

/// Builds a temporary local vector before returning or freezing an arena slice.
struct LocalSliceVisitor<'de, T, A: Allocator + Clone> {
    arena: &'de LocalArena<A>,
    marker: PhantomData<fn() -> T>,
}

impl<'de, T, A: Allocator + Clone> LocalSliceVisitor<'de, T, A> {
    const fn new(arena: &'de LocalArena<A>) -> Self {
        Self {
            arena,
            marker: PhantomData,
        }
    }
}

impl<'de, T, A> LocalSliceVisitor<'de, T, A>
where
    T: LocalDeserializeIn<'de, A>,
    A: Allocator + Clone,
{
    fn deserialize_vec<S>(self, mut sequence: S) -> Result<LocalVec<'de, T, A>, S::Error>
    where
        S: SeqAccess<'de>,
    {
        let mut values = self
            .arena
            .try_alloc_vec_with_capacity(sequence.size_hint().unwrap_or(0))
            .map_err(S::Error::custom)?;
        while let Some(value) = sequence.next_element_seed(LocalDeserializeInSeed::<T, A>::new(self.arena))? {
            values.try_push(value).map_err(S::Error::custom)?;
        }
        Ok(values)
    }
}

macro_rules! deserialize_via_serde {
    ($($ty:ty),+ $(,)?) => {
        $(
            impl<'de, A: Allocator + Clone> LocalDeserializeIn<'de, A> for $ty {
                #[inline]
                fn deserialize_in<D>(_arena: &'de LocalArena<A>, deserializer: D) -> Result<Self, D::Error>
                where
                    D: Deserializer<'de>,
                {
                    Deserialize::deserialize(deserializer)
                }
            }
        )+
    };
}

deserialize_via_serde!(
    (),
    bool,
    char,
    i8,
    i16,
    i32,
    i64,
    i128,
    isize,
    u8,
    u16,
    u32,
    u64,
    u128,
    usize,
    f32,
    f64,
    &'de str
);

#[cfg(any(test, feature = "serde_json"))]
deserialize_via_serde!(&'de serde_json::value::RawValue);

impl<'de, T, A> LocalDeserializeIn<'de, A> for Option<T>
where
    T: LocalDeserializeIn<'de, A>,
    A: Allocator + Clone,
{
    fn deserialize_in<D>(arena: &'de LocalArena<A>, deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct OptionVisitor<'de, T, A: Allocator + Clone> {
            arena: &'de LocalArena<A>,
            marker: PhantomData<fn() -> T>,
        }

        impl<'de, T, A> Visitor<'de> for OptionVisitor<'de, T, A>
        where
            T: LocalDeserializeIn<'de, A>,
            A: Allocator + Clone,
        {
            type Value = Option<T>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("an optional value")
            }

            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(None)
            }

            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(None)
            }

            fn visit_some<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
            where
                D: Deserializer<'de>,
            {
                LocalDeserializeInSeed::<T, A>::new(self.arena).deserialize(deserializer).map(Some)
            }
        }

        deserializer.deserialize_option(OptionVisitor {
            arena,
            marker: PhantomData,
        })
    }
}

impl<'de, A: Allocator + Clone> LocalDeserializeIn<'de, A> for LocalCow<'de, str, A> {
    fn deserialize_in<D>(arena: &'de LocalArena<A>, deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct CowVisitor<'de, A: Allocator + Clone>(&'de LocalArena<A>);

        impl<'de, A: Allocator + Clone> Visitor<'de> for CowVisitor<'de, A> {
            type Value = LocalCow<'de, str, A>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a string")
            }

            fn visit_borrowed_str<E: de::Error>(self, value: &'de str) -> Result<Self::Value, E> {
                Ok(LocalCow::Borrowed(value))
            }

            fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
                self.0.try_alloc_str_box(value).map(LocalCow::Owned).map_err(E::custom)
            }

            fn visit_string<E: de::Error>(self, value: alloc::string::String) -> Result<Self::Value, E> {
                self.visit_str(&value)
            }
        }

        deserializer.deserialize_str(CowVisitor(arena))
    }
}

impl<'de, A: Allocator + Clone> LocalDeserializeIn<'de, A> for LocalCow<'de, [u8], A> {
    fn deserialize_in<D>(arena: &'de LocalArena<A>, deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct CowVisitor<'de, A: Allocator + Clone>(&'de LocalArena<A>);

        impl<'de, A: Allocator + Clone> Visitor<'de> for CowVisitor<'de, A> {
            type Value = LocalCow<'de, [u8], A>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a byte string")
            }

            fn visit_borrowed_bytes<E: de::Error>(self, value: &'de [u8]) -> Result<Self::Value, E> {
                Ok(LocalCow::Borrowed(value))
            }

            fn visit_bytes<E: de::Error>(self, value: &[u8]) -> Result<Self::Value, E> {
                self.0.try_alloc_slice_copy_box(value).map(LocalCow::Owned).map_err(E::custom)
            }

            fn visit_byte_buf<E: de::Error>(self, value: alloc::vec::Vec<u8>) -> Result<Self::Value, E> {
                self.visit_bytes(&value)
            }

            fn visit_seq<S>(self, mut sequence: S) -> Result<Self::Value, S::Error>
            where
                S: SeqAccess<'de>,
            {
                let mut bytes = self
                    .0
                    // #[gamma::skip(literal.int_increment, reason = "A missing size hint uses capacity zero; choosing one only changes the initial reservation and does not change the decoded bytes")]
                    .try_alloc_vec_with_capacity(sequence.size_hint().unwrap_or(0))
                    .map_err(S::Error::custom)?;
                while let Some(byte) = sequence.next_element::<u8>()? {
                    bytes.try_push(byte).map_err(S::Error::custom)?;
                }
                bytes.try_into_boxed_slice().map(LocalCow::Owned).map_err(S::Error::custom)
            }
        }

        deserializer.deserialize_bytes(CowVisitor(arena))
    }
}

impl<'de, A: Allocator + Clone> LocalDeserializeIn<'de, A> for LocalBox<str, A> {
    fn deserialize_in<D>(arena: &'de LocalArena<A>, deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct StringVisitor<'de, A: Allocator + Clone>(&'de LocalArena<A>);

        impl<'de, A: Allocator + Clone> Visitor<'de> for StringVisitor<'de, A> {
            type Value = LocalBox<str, A>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a string")
            }

            fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
                self.0.try_alloc_str_box(value).map_err(E::custom)
            }

            fn visit_borrowed_str<E: de::Error>(self, value: &'de str) -> Result<Self::Value, E> {
                self.visit_str(value)
            }

            fn visit_string<E: de::Error>(self, value: alloc::string::String) -> Result<Self::Value, E> {
                self.visit_str(&value)
            }
        }

        deserializer.deserialize_str(StringVisitor(arena))
    }
}

impl<'de, A: Allocator + Clone> LocalDeserializeIn<'de, A> for LocalRc<str, A> {
    fn deserialize_in<D>(arena: &'de LocalArena<A>, deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct StringVisitor<'de, A: Allocator + Clone>(&'de LocalArena<A>);

        impl<'de, A: Allocator + Clone> Visitor<'de> for StringVisitor<'de, A> {
            type Value = LocalRc<str, A>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a string")
            }

            fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
                self.0.try_alloc_str_rc(value).map_err(E::custom)
            }

            fn visit_borrowed_str<E: de::Error>(self, value: &'de str) -> Result<Self::Value, E> {
                self.visit_str(value)
            }

            fn visit_string<E: de::Error>(self, value: alloc::string::String) -> Result<Self::Value, E> {
                self.visit_str(&value)
            }
        }

        deserializer.deserialize_str(StringVisitor(arena))
    }
}

impl<'de, A: Allocator + Clone> LocalDeserializeIn<'de, A> for crate::strings::LocalString<'de, A> {
    fn deserialize_in<D>(arena: &'de LocalArena<A>, deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct StringVisitor<'de, A: Allocator + Clone>(&'de LocalArena<A>);

        impl<'de, A: Allocator + Clone> Visitor<'de> for StringVisitor<'de, A> {
            type Value = crate::strings::LocalString<'de, A>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a string")
            }

            fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
                crate::strings::LocalString::try_from_str_in(value, self.0).map_err(E::custom)
            }

            fn visit_borrowed_str<E: de::Error>(self, value: &'de str) -> Result<Self::Value, E> {
                self.visit_str(value)
            }

            fn visit_string<E: de::Error>(self, value: alloc::string::String) -> Result<Self::Value, E> {
                self.visit_str(&value)
            }
        }

        deserializer.deserialize_str(StringVisitor(arena))
    }
}

impl<'de, T, A> LocalDeserializeIn<'de, A> for LocalVec<'de, T, A>
where
    T: 'de + LocalDeserializeIn<'de, A>,
    A: Allocator + Clone,
{
    fn deserialize_in<D>(arena: &'de LocalArena<A>, deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct VecImpl<'de, T, A: Allocator + Clone>(LocalSliceVisitor<'de, T, A>);

        impl<'de, T, A> Visitor<'de> for VecImpl<'de, T, A>
        where
            T: 'de + LocalDeserializeIn<'de, A>,
            A: Allocator + Clone,
        {
            type Value = LocalVec<'de, T, A>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a sequence")
            }

            fn visit_seq<S>(self, seq: S) -> Result<Self::Value, S::Error>
            where
                S: SeqAccess<'de>,
            {
                self.0.deserialize_vec(seq)
            }
        }

        deserializer.deserialize_seq(VecImpl(LocalSliceVisitor::new(arena)))
    }
}

macro_rules! slice_deserialize {
    ($pointer:ident, $freeze:ident) => {
        impl<'de, T: 'de, A> LocalDeserializeIn<'de, A> for $pointer<[T], A>
        where
            T: LocalDeserializeIn<'de, A>,
            A: Allocator + Clone,
        {
            fn deserialize_in<D>(arena: &'de LocalArena<A>, deserializer: D) -> Result<Self, D::Error>
            where
                D: Deserializer<'de>,
            {
                struct SliceImpl<'de, T, A: Allocator + Clone>(LocalSliceVisitor<'de, T, A>);

                impl<'de, T: 'de, A> Visitor<'de> for SliceImpl<'de, T, A>
                where
                    T: LocalDeserializeIn<'de, A>,
                    A: Allocator + Clone,
                {
                    type Value = $pointer<[T], A>;

                    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                        formatter.write_str("a sequence")
                    }

                    fn visit_seq<S>(self, sequence: S) -> Result<Self::Value, S::Error>
                    where
                        S: SeqAccess<'de>,
                    {
                        self.0.deserialize_vec(sequence)?.$freeze().map_err(S::Error::custom)
                    }
                }

                deserializer.deserialize_seq(SliceImpl(LocalSliceVisitor::new(arena)))
            }
        }
    };
}

slice_deserialize!(LocalBox, try_into_boxed_slice);
slice_deserialize!(LocalRc, try_into_rc_slice);

impl<'de, T, A> LocalDeserializeIn<'de, A> for LocalBox<T, A>
where
    T: LocalDeserializeIn<'de, A> + SmartPointerPointee,
    A: Allocator + Clone,
{
    fn deserialize_in<D>(arena: &'de LocalArena<A>, deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        T::deserialize_in(arena, deserializer).and_then(|value| arena.try_alloc_box(value).map_err(D::Error::custom))
    }
}

impl<'de, T, A> LocalDeserializeIn<'de, A> for LocalRc<T, A>
where
    T: LocalDeserializeIn<'de, A> + SmartPointerPointee,
    A: Allocator + Clone,
{
    fn deserialize_in<D>(arena: &'de LocalArena<A>, deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        T::deserialize_in(arena, deserializer).and_then(|value| arena.try_alloc_rc(value).map_err(D::Error::custom))
    }
}

#[cfg(any(test, feature = "utf16"))]
impl<'de, A: Allocator + Clone> LocalDeserializeIn<'de, A> for crate::strings::LocalUtf16String<'de, A> {
    fn deserialize_in<D>(arena: &'de LocalArena<A>, deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct Utf16Visitor<'de, A: Allocator + Clone>(&'de LocalArena<A>);

        impl<'de, A: Allocator + Clone> Visitor<'de> for Utf16Visitor<'de, A> {
            type Value = crate::strings::LocalUtf16String<'de, A>;

            // #[gamma::skip(fn_value.ok_default, literal.str_to_empty, literal.str_to_xyzzy, reason = "Serde error diagnostic wording is advisory and does not change whether UTF-16 string input is accepted")]
            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a UTF-16 string")
            }

            fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
                // #[gamma::skip(expr.decrement, expr.increment, reason = "The UTF-8 byte length is an initial-capacity hint for a growable UTF-16 buffer; changing it by one only changes reservation size")]
                let mut result = crate::strings::LocalUtf16String::try_with_capacity_in(value.len(), self.0).map_err(E::custom)?;
                // #[gamma::skip(try.propagate_to_unwrap, reason = "The initial capacity is at least the number of UTF-16 code units required by the valid UTF-8 input, so extending cannot allocate")]
                result.try_push_from_str(value).map_err(E::custom)?;
                Ok(result)
            }

            fn visit_borrowed_str<E: de::Error>(self, value: &'de str) -> Result<Self::Value, E> {
                self.visit_str(value)
            }

            fn visit_string<E: de::Error>(self, value: alloc::string::String) -> Result<Self::Value, E> {
                self.visit_str(&value)
            }
        }

        deserializer.deserialize_str(Utf16Visitor(arena))
    }
}

macro_rules! utf16_pointer {
    ($pointer:ident, $allocate:ident) => {
        #[cfg(any(test, feature = "utf16"))]
        impl<'de, A: Allocator + Clone> LocalDeserializeIn<'de, A> for $pointer<crate::strings::Utf16Str, A> {
            fn deserialize_in<D>(arena: &'de LocalArena<A>, deserializer: D) -> Result<Self, D::Error>
            where
                D: Deserializer<'de>,
            {
                struct Utf16Visitor<'de, A: Allocator + Clone>(&'de LocalArena<A>);

                impl<'de, A: Allocator + Clone> Visitor<'de> for Utf16Visitor<'de, A> {
                    type Value = $pointer<crate::strings::Utf16Str, A>;

                    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                        formatter.write_str("a UTF-16 string")
                    }

                    fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
                        self.0.$allocate(value).map_err(E::custom)
                    }

                    fn visit_borrowed_str<E: de::Error>(self, value: &'de str) -> Result<Self::Value, E> {
                        self.visit_str(value)
                    }

                    fn visit_string<E: de::Error>(self, value: alloc::string::String) -> Result<Self::Value, E> {
                        self.visit_str(&value)
                    }
                }

                deserializer.deserialize_str(Utf16Visitor(arena))
            }
        }
    };
}

utf16_pointer!(LocalBox, try_alloc_utf16_str_box_from_str);
utf16_pointer!(LocalRc, try_alloc_utf16_str_rc_from_str);

#[cfg(any(test, feature = "utf16"))]
macro_rules! serialize_local_utf16_pointer {
    ($pointer:ident) => {
        impl<A: Allocator + Clone> serde::Serialize for $pointer<crate::strings::Utf16Str, A> {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.collect_str(self.as_widestring_utf16_str())
            }
        }
    };
}

#[cfg(any(test, feature = "utf16"))]
serialize_local_utf16_pointer!(LocalBox);
#[cfg(any(test, feature = "utf16"))]
serialize_local_utf16_pointer!(LocalRc);

impl<A: Allocator + Clone> LocalArena<A> {
    /// Deserialize a single-threaded arena-aware value.
    ///
    /// # Errors
    ///
    /// Returns an error from the deserializer for invalid input or allocation
    /// failure.
    pub fn deserialize<'de, T, D>(&'de self, deserializer: D) -> Result<T, D::Error>
    where
        T: LocalDeserializeIn<'de, A>,
        D: Deserializer<'de>,
    {
        T::deserialize_in(self, deserializer)
    }

    /// Deserialize a value and store its root in an arena-local [`crate::Alloc`].
    ///
    /// # Errors
    ///
    /// Returns an error from the deserializer for invalid input or allocation
    /// failure.
    pub fn deserialize_alloc<'arena, 'de, T, D>(&'arena self, deserializer: D) -> Result<crate::Alloc<'arena, T>, D::Error>
    where
        'arena: 'de,
        T: LocalDeserializeIn<'de, A>,
        D: Deserializer<'de>,
    {
        T::deserialize_in(self, deserializer).and_then(|value| self.try_alloc(value).map_err(D::Error::custom))
    }

    /// Deserialize a single-threaded arena-aware value while enforcing limits.
    ///
    /// # Errors
    ///
    /// Returns an error from the deserializer for invalid input, allocation
    /// failure, or a limit violation.
    pub fn deserialize_with_limits<'de, T, D>(&'de self, deserializer: D, limits: DeserializationLimits) -> Result<T, D::Error>
    where
        T: LocalDeserializeIn<'de, A>,
        D: Deserializer<'de>,
    {
        super::limits::deserialize_seed_with_limits(deserializer, LocalDeserializeInSeed::<T, A>::new(self), limits)
    }

    /// Deserialize a limited value and store its root in an arena-local
    /// [`crate::Alloc`].
    ///
    /// # Errors
    ///
    /// Returns an error from the deserializer for invalid input, allocation
    /// failure, or a limit violation.
    pub fn deserialize_alloc_with_limits<'arena, 'de, T, D>(
        &'arena self,
        deserializer: D,
        limits: DeserializationLimits,
    ) -> Result<crate::Alloc<'arena, T>, D::Error>
    where
        'arena: 'de,
        T: LocalDeserializeIn<'de, A>,
        D: Deserializer<'de>,
    {
        self.deserialize_with_limits(deserializer, limits)
            .and_then(|value| self.try_alloc(value).map_err(D::Error::custom))
    }
}

#[cfg(test)]
mod tests {
    use serde::de::value::{Error, SeqDeserializer, StrDeserializer};

    use crate::strings::LocalString;
    use crate::vec::LocalVec;
    use crate::{LocalArena, LocalBox, LocalRc};

    #[derive(crate::de::LocalDeserializeIn)]
    #[multitude(crate = "crate")]
    struct Record {
        name: LocalBox<str>,
        values: LocalRc<[u64]>,
        enabled: bool,
    }

    #[test]
    fn derive_deserializes_local_smart_pointers() {
        let arena = LocalArena::new();
        let value: Record = arena.deserialize_json(r#"{"name":"local","values":[4,7],"enabled":true}"#).unwrap();

        assert_eq!(value.name.as_str(), "local");
        assert_eq!(&*value.values, &[4, 7]);
        assert!(value.enabled);
    }

    #[test]
    fn local_string_deserializes_from_a_generic_deserializer() {
        let arena = LocalArena::new();
        let text: LocalString<'_, _> = arena.deserialize(StrDeserializer::<Error>::new("text")).unwrap();

        assert_eq!(text.as_str(), "text");
    }

    #[test]
    fn local_vector_deserializes_from_a_generic_deserializer() {
        let arena = LocalArena::new();
        let values: LocalVec<'_, u64> = arena
            .deserialize(SeqDeserializer::<_, Error>::new([2_u64, 3, 5].into_iter()))
            .unwrap();

        assert!(core::ptr::eq(values.arena(), &raw const arena));
        assert_eq!(values.as_slice(), &[2, 3, 5]);
    }
}
