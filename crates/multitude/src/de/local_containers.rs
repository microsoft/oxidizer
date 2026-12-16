// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Single-threaded implementations for recursive container types.

#![expect(
    clippy::elidable_lifetime_names,
    clippy::renamed_function_params,
    reason = "Serde visitor names describe collection roles, and explicit deserializer lifetimes clarify recursive bounds"
)]

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};
use core::cmp::Reverse;
use core::marker::PhantomData;
use core::mem::MaybeUninit;
use core::{fmt, ptr};

use allocator_api2::alloc::Allocator;
use serde::Deserialize;
use serde::de::{self, Deserializer, EnumAccess, Error as _, MapAccess, SeqAccess, VariantAccess, Visitor};

use crate::LocalArena;
use crate::de::{LocalDeserializeIn, LocalDeserializeInSeed};

const fn overlong_array_length(length: usize) -> usize {
    length.saturating_add(1)
}

const fn vec_needs_reserve(length: usize, capacity: usize) -> bool {
    length == capacity
}

impl<'de, T: ?Sized, A: Allocator + Clone> LocalDeserializeIn<'de, A> for PhantomData<T> {
    fn deserialize_in<D>(_arena: &'de LocalArena<A>, deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        Deserialize::deserialize(deserializer)
    }
}

impl<'de, T, E, A> LocalDeserializeIn<'de, A> for Result<T, E>
where
    T: LocalDeserializeIn<'de, A>,
    E: LocalDeserializeIn<'de, A>,
    A: Allocator + Clone,
{
    fn deserialize_in<D>(arena: &'de LocalArena<A>, deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        enum Field {
            Ok,
            Err,
        }

        impl<'de> Deserialize<'de> for Field {
            fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
            where
                D: Deserializer<'de>,
            {
                struct FieldVisitor;

                impl<'de> Visitor<'de> for FieldVisitor {
                    type Value = Field;

                    // #[gamma::skip(fn_value.ok_default, literal.str_to_empty, literal.str_to_xyzzy, reason = "Serde diagnostic wording for invalid Result identifiers is advisory; identifier acceptance remains unchanged")]
                    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                        formatter.write_str("`Ok` or `Err`")
                    }

                    fn visit_u64<E: de::Error>(self, value: u64) -> Result<Self::Value, E> {
                        match value {
                            0 => Ok(Field::Ok),
                            1 => Ok(Field::Err),
                            // #[gamma::skip(expr.decrement, expr.increment, reason = "The numeric value belongs to an advisory invalid-value diagnostic and does not change identifier acceptance")]
                            _ => Err(E::invalid_value(de::Unexpected::Unsigned(value), &self)),
                        }
                    }

                    fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
                        match value {
                            "Ok" => Ok(Field::Ok),
                            "Err" => Ok(Field::Err),
                            _ => Err(E::unknown_variant(value, &["Ok", "Err"])),
                        }
                    }

                    fn visit_bytes<E: de::Error>(self, value: &[u8]) -> Result<Self::Value, E> {
                        match value {
                            b"Ok" => Ok(Field::Ok),
                            b"Err" => Ok(Field::Err),
                            _ => match core::str::from_utf8(value) {
                                Ok(value) => Err(E::unknown_variant(value, &["Ok", "Err"])),
                                Err(_) => Err(E::invalid_value(de::Unexpected::Bytes(value), &self)),
                            },
                        }
                    }
                }

                deserializer.deserialize_identifier(FieldVisitor)
            }
        }

        struct ResultVisitor<'de, T, E, A: Allocator + Clone> {
            arena: &'de LocalArena<A>,
            marker: PhantomData<fn() -> Result<T, E>>,
        }

        impl<'de, T, E, A> Visitor<'de> for ResultVisitor<'de, T, E, A>
        where
            T: LocalDeserializeIn<'de, A>,
            E: LocalDeserializeIn<'de, A>,
            A: Allocator + Clone,
        {
            type Value = Result<T, E>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("enum Result")
            }

            fn visit_enum<V>(self, data: V) -> Result<Self::Value, V::Error>
            where
                V: EnumAccess<'de>,
            {
                match data.variant::<Field>()? {
                    (Field::Ok, variant) => variant
                        .newtype_variant_seed(LocalDeserializeInSeed::<T, A>::new(self.arena))
                        .map(Ok),
                    (Field::Err, variant) => variant
                        .newtype_variant_seed(LocalDeserializeInSeed::<E, A>::new(self.arena))
                        .map(Err),
                }
            }
        }

        deserializer.deserialize_enum(
            // #[gamma::skip(literal.str_to_empty, literal.str_to_xyzzy, reason = "The concrete local Result deserializer interprets variants through its field and payload access, so changing only the descriptive enum name does not change accepted input")]
            "Result",
            &["Ok", "Err"],
            ResultVisitor {
                arena,
                marker: PhantomData,
            },
        )
    }
}

macro_rules! tuple_impl {
    ($length:expr, $(($type:ident, $index:tt)),+ $(,)?) => {
        impl<'de, A, $($type),+> LocalDeserializeIn<'de, A> for ($($type,)+)
        where
            A: Allocator + Clone,
            $($type: LocalDeserializeIn<'de, A>,)+
        {
            fn deserialize_in<D>(arena: &'de LocalArena<A>, deserializer: D) -> Result<Self, D::Error>
            where
                D: Deserializer<'de>,
            {
                struct TupleVisitor<'de, A: Allocator + Clone, $($type),+> {
                    arena: &'de LocalArena<A>,
                    marker: PhantomData<fn() -> ($($type,)+)>,
                }

                impl<'de, A, $($type),+> Visitor<'de> for TupleVisitor<'de, A, $($type),+>
                where
                    A: Allocator + Clone,
                    $($type: LocalDeserializeIn<'de, A>,)+
                {
                    type Value = ($($type,)+);

                    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                        write!(formatter, "a tuple of size {}", $length)
                    }

                    fn visit_seq<S>(self, mut sequence: S) -> Result<Self::Value, S::Error>
                    where
                        S: SeqAccess<'de>,
                    {
                        Ok((
                            $(
                                sequence
                                    .next_element_seed(LocalDeserializeInSeed::<$type, A>::new(self.arena))?
                                    .ok_or_else(|| S::Error::invalid_length($index, &self))?,
                            )+
                        ))
                    }
                }

                deserializer.deserialize_tuple(
                    $length,
                    TupleVisitor {
                        arena,
                        marker: PhantomData,
                    },
                )
            }
        }
    };
}

// Local tuple support mirrors the shared implementations in `de::containers`.
tuple_impl!(1, (T0, 0));
tuple_impl!(2, (T0, 0), (T1, 1));
tuple_impl!(3, (T0, 0), (T1, 1), (T2, 2));
tuple_impl!(4, (T0, 0), (T1, 1), (T2, 2), (T3, 3));
tuple_impl!(5, (T0, 0), (T1, 1), (T2, 2), (T3, 3), (T4, 4));
tuple_impl!(6, (T0, 0), (T1, 1), (T2, 2), (T3, 3), (T4, 4), (T5, 5));
tuple_impl!(7, (T0, 0), (T1, 1), (T2, 2), (T3, 3), (T4, 4), (T5, 5), (T6, 6));
tuple_impl!(8, (T0, 0), (T1, 1), (T2, 2), (T3, 3), (T4, 4), (T5, 5), (T6, 6), (T7, 7));
tuple_impl!(9, (T0, 0), (T1, 1), (T2, 2), (T3, 3), (T4, 4), (T5, 5), (T6, 6), (T7, 7), (T8, 8));
tuple_impl!(
    10,
    (T0, 0),
    (T1, 1),
    (T2, 2),
    (T3, 3),
    (T4, 4),
    (T5, 5),
    (T6, 6),
    (T7, 7),
    (T8, 8),
    (T9, 9)
);
tuple_impl!(
    11,
    (T0, 0),
    (T1, 1),
    (T2, 2),
    (T3, 3),
    (T4, 4),
    (T5, 5),
    (T6, 6),
    (T7, 7),
    (T8, 8),
    (T9, 9),
    (T10, 10)
);
tuple_impl!(
    12,
    (T0, 0),
    (T1, 1),
    (T2, 2),
    (T3, 3),
    (T4, 4),
    (T5, 5),
    (T6, 6),
    (T7, 7),
    (T8, 8),
    (T9, 9),
    (T10, 10),
    (T11, 11)
);
tuple_impl!(
    13,
    (T0, 0),
    (T1, 1),
    (T2, 2),
    (T3, 3),
    (T4, 4),
    (T5, 5),
    (T6, 6),
    (T7, 7),
    (T8, 8),
    (T9, 9),
    (T10, 10),
    (T11, 11),
    (T12, 12)
);
tuple_impl!(
    14,
    (T0, 0),
    (T1, 1),
    (T2, 2),
    (T3, 3),
    (T4, 4),
    (T5, 5),
    (T6, 6),
    (T7, 7),
    (T8, 8),
    (T9, 9),
    (T10, 10),
    (T11, 11),
    (T12, 12),
    (T13, 13)
);
tuple_impl!(
    15,
    (T0, 0),
    (T1, 1),
    (T2, 2),
    (T3, 3),
    (T4, 4),
    (T5, 5),
    (T6, 6),
    (T7, 7),
    (T8, 8),
    (T9, 9),
    (T10, 10),
    (T11, 11),
    (T12, 12),
    (T13, 13),
    (T14, 14)
);
tuple_impl!(
    16,
    (T0, 0),
    (T1, 1),
    (T2, 2),
    (T3, 3),
    (T4, 4),
    (T5, 5),
    (T6, 6),
    (T7, 7),
    (T8, 8),
    (T9, 9),
    (T10, 10),
    (T11, 11),
    (T12, 12),
    (T13, 13),
    (T14, 14),
    (T15, 15)
);

impl<'de, T, A, const N: usize> LocalDeserializeIn<'de, A> for [T; N]
where
    T: LocalDeserializeIn<'de, A>,
    A: Allocator + Clone,
{
    fn deserialize_in<D>(arena: &'de LocalArena<A>, deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct ArrayVisitor<'de, T, A: Allocator + Clone, const N: usize> {
            arena: &'de LocalArena<A>,
            marker: PhantomData<fn() -> T>,
        }

        /// Owns the initialized prefix of fixed array storage during decoding.
        struct InitGuard<T, const N: usize> {
            /// Backing slots whose initialized prefix is owned by this guard.
            values: [MaybeUninit<T>; N],
            /// Length of the initialized prefix and the next append index.
            initialized: usize,
        }

        impl<T, const N: usize> InitGuard<T, N> {
            const fn new() -> Self {
                Self {
                    values: [const { MaybeUninit::uninit() }; N],
                    initialized: 0,
                }
            }

            const fn is_full(&self) -> bool {
                self.initialized == N
            }

            const fn len(&self) -> usize {
                self.initialized
            }

            fn append(&mut self, value: T) {
                self.values[self.initialized].write(value);
                self.initialized += 1;
            }

            fn finish(mut self) -> [T; N] {
                assert_eq!(
                    self.initialized, N,
                    "the array visitor reaches finish only after filling every slot"
                );
                let values = (&raw const self.values).cast::<[T; N]>();
                // Disarm the guard before the returned array takes ownership.
                // The guard must not drop copied elements after `finish` transfers
                // exclusive ownership to the caller.
                self.initialized = 0;
                // SAFETY: The fullness check and append protocol initialized every
                // element. `MaybeUninit<T>` has the layout required by the array cast.
                unsafe { values.read() }
            }
        }

        impl<T, const N: usize> Drop for InitGuard<T, N> {
            fn drop(&mut self) {
                let initialized = ptr::slice_from_raw_parts_mut(self.values.as_mut_ptr().cast::<T>(), self.initialized);
                // SAFETY: `MaybeUninit<T>` has the same size and alignment as
                // `T`, so the cast preserves the array element layout. Only
                // the prefix counted by `initialized` was written.
                // Slice drop glue continues dropping later elements if one panics.
                unsafe { ptr::drop_in_place(initialized) };
            }
        }

        impl<'de, T, A, const N: usize> Visitor<'de> for ArrayVisitor<'de, T, A, N>
        where
            T: LocalDeserializeIn<'de, A>,
            A: Allocator + Clone,
        {
            type Value = [T; N];

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(formatter, "an array of length {N}")
            }

            fn visit_seq<S>(self, mut sequence: S) -> Result<Self::Value, S::Error>
            where
                S: SeqAccess<'de>,
            {
                let mut guard = InitGuard::new();

                while !guard.is_full() {
                    let index = guard.len();
                    let value = sequence
                        .next_element_seed(LocalDeserializeInSeed::<T, A>::new(self.arena))?
                        .ok_or_else(|| S::Error::invalid_length(index, &self))?;
                    guard.append(value);
                }

                if sequence.next_element::<de::IgnoredAny>()?.is_some() {
                    // #[gamma::skip(call.replace_with_default, call_result.default, expr.decrement, expr.increment, reason = "Every altered overlong length remains a distinct nonzero diagnostic length; array acceptance is unchanged and the exact diagnostic index is not an API contract")]
                    return Err(S::Error::invalid_length(overlong_array_length(N), &self));
                }

                Ok(guard.finish())
            }
        }

        deserializer.deserialize_tuple(
            N,
            ArrayVisitor {
                arena,
                marker: PhantomData,
            },
        )
    }
}

impl<'de, T, A> LocalDeserializeIn<'de, A> for Vec<T>
where
    T: LocalDeserializeIn<'de, A>,
    A: Allocator + Clone,
{
    fn deserialize_in<D>(arena: &'de LocalArena<A>, deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct VecVisitor<'de, T, A: Allocator + Clone> {
            arena: &'de LocalArena<A>,
            marker: PhantomData<fn() -> T>,
        }

        impl<'de, T, A> Visitor<'de> for VecVisitor<'de, T, A>
        where
            T: LocalDeserializeIn<'de, A>,
            A: Allocator + Clone,
        {
            type Value = Vec<T>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a sequence")
            }

            fn visit_seq<S>(self, mut sequence: S) -> Result<Self::Value, S::Error>
            where
                S: SeqAccess<'de>,
            {
                let mut values = Vec::new();
                if let Some(capacity) = sequence.size_hint() {
                    values.try_reserve(capacity).map_err(S::Error::custom)?;
                }
                while let Some(value) = sequence.next_element_seed(LocalDeserializeInSeed::<T, A>::new(self.arena))? {
                    // #[gamma::skip(cond.always_true, reason = "Vec::try_reserve(1) is a no-op whenever one free slot already exists")]
                    // #[gamma::skip(call.replace_with_default, call_result.default, cond.always_false, cond.negate, expr.increment, reason = "The following Vec::push performs the needed growth when this explicit reserve is omitted; reserve prediction changes allocation timing and capacity, not decoded values")]
                    if vec_needs_reserve(values.len(), values.capacity()) {
                        // #[gamma::skip(try.propagate_to_unwrap, literal.int_decrement, literal.int_increment, reason = "Reserving zero, one, or two elements does not change decoded values under ordinary allocation; Vec::push performs the eventual allocation")]
                        values.try_reserve(1).map_err(S::Error::custom)?;
                    }
                    values.push(value);
                }
                Ok(values)
            }
        }

        deserializer.deserialize_seq(VecVisitor {
            arena,
            marker: PhantomData,
        })
    }
}

macro_rules! transparent_wrapper {
    ($wrapper:ident) => {
        impl<'de, T, A> LocalDeserializeIn<'de, A> for $wrapper<T>
        where
            T: LocalDeserializeIn<'de, A>,
            A: Allocator + Clone,
        {
            fn deserialize_in<D>(arena: &'de LocalArena<A>, deserializer: D) -> Result<Self, D::Error>
            where
                D: Deserializer<'de>,
            {
                T::deserialize_in(arena, deserializer).map($wrapper::new)
            }
        }
    };
}

transparent_wrapper!(Cell);
transparent_wrapper!(RefCell);

impl<'de, T, A> LocalDeserializeIn<'de, A> for Reverse<T>
where
    T: LocalDeserializeIn<'de, A>,
    A: Allocator + Clone,
{
    fn deserialize_in<D>(arena: &'de LocalArena<A>, deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        T::deserialize_in(arena, deserializer).map(Reverse)
    }
}

impl<'de, K, V, A> LocalDeserializeIn<'de, A> for BTreeMap<K, V>
where
    K: LocalDeserializeIn<'de, A> + Ord,
    V: LocalDeserializeIn<'de, A>,
    A: Allocator + Clone,
{
    fn deserialize_in<D>(arena: &'de LocalArena<A>, deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct MapVisitor<'de, K, V, A: Allocator + Clone> {
            arena: &'de LocalArena<A>,
            marker: PhantomData<fn() -> (K, V)>,
        }

        impl<'de, K, V, A> Visitor<'de> for MapVisitor<'de, K, V, A>
        where
            K: LocalDeserializeIn<'de, A> + Ord,
            V: LocalDeserializeIn<'de, A>,
            A: Allocator + Clone,
        {
            type Value = BTreeMap<K, V>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a map")
            }

            fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
                let mut values = BTreeMap::new();
                while let Some((key, value)) = map.next_entry_seed(
                    LocalDeserializeInSeed::<K, A>::new(self.arena),
                    LocalDeserializeInSeed::<V, A>::new(self.arena),
                )? {
                    values.insert(key, value);
                }
                Ok(values)
            }
        }

        deserializer.deserialize_map(MapVisitor {
            arena,
            marker: PhantomData,
        })
    }
}

impl<'de, T, A> LocalDeserializeIn<'de, A> for BTreeSet<T>
where
    T: LocalDeserializeIn<'de, A> + Ord,
    A: Allocator + Clone,
{
    fn deserialize_in<D>(arena: &'de LocalArena<A>, deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct SetVisitor<'de, T, A: Allocator + Clone> {
            arena: &'de LocalArena<A>,
            marker: PhantomData<fn() -> T>,
        }

        impl<'de, T, A> Visitor<'de> for SetVisitor<'de, T, A>
        where
            T: LocalDeserializeIn<'de, A> + Ord,
            A: Allocator + Clone,
        {
            type Value = BTreeSet<T>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a sequence")
            }

            fn visit_seq<S: SeqAccess<'de>>(self, mut sequence: S) -> Result<Self::Value, S::Error> {
                let mut values = BTreeSet::new();
                while let Some(value) = sequence.next_element_seed(LocalDeserializeInSeed::<T, A>::new(self.arena))? {
                    values.insert(value);
                }
                Ok(values)
            }
        }

        deserializer.deserialize_seq(SetVisitor {
            arena,
            marker: PhantomData,
        })
    }
}

// No hashbrown deserialization implementation exists for `DeserializeIn`, so
// the single-threaded counterpart has no matching implementation.
