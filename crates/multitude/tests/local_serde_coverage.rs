// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Public API coverage for local Serde deserialization.

#![cfg(feature = "serde")]
#![allow(clippy::std_instead_of_core, reason = "integration tests use std")]
#![allow(clippy::unwrap_used, reason = "test assertions use unwrap")]
#![allow(clippy::items_after_statements, reason = "test-local helpers stay near their use")]
#![allow(clippy::assertions_on_result_states, reason = "tests deliberately exercise error paths")]
#![allow(clippy::float_cmp, reason = "tests use exactly representable values")]
#![allow(clippy::renamed_function_params, reason = "Serde visitors name decoded values")]
#![allow(clippy::type_complexity, reason = "tuple arities are the behavior under test")]
#![allow(clippy::too_many_lines, reason = "data-model matrices stay together")]
#![allow(clippy::elidable_lifetime_names, reason = "lifetimes make replay inputs explicit")]
#![allow(clippy::panic, reason = "the rejecting allocator cannot legally deallocate")]

use core::alloc::Layout;
use core::cell::{Cell, RefCell};
use core::cmp::Reverse;
use core::fmt;
use core::marker::PhantomData;
use core::ptr::NonNull;
#[cfg(not(miri))]
use std::alloc::{GlobalAlloc, Layout as StdLayout, System as StdSystem};
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use allocator_api2::alloc::{AllocError, Allocator};
use common::FailingAllocator;
use multitude::de::__local_private::LocalTaggedContent;
use multitude::de::{
    DeserializationLimits, DeserializeIn, JsonEachError, LocalDeserializeIn, LocalDeserializeInSeed, LocalDeserializeSeed,
};
#[cfg(feature = "utf16")]
use multitude::strings::{LocalUtf16String, Utf16Str};
use multitude::vec::LocalVec;
use multitude::{Arena, Box as ArenaBox, LocalArena, LocalBox, LocalCow, LocalRc};
use multitude_testing as common;
use serde::Deserialize;
use serde::de::value::{
    BoolDeserializer, BorrowedBytesDeserializer, BorrowedStrDeserializer, Error as ValueError, SeqDeserializer, StrDeserializer,
    StringDeserializer, U64Deserializer,
};
use serde::de::{DeserializeSeed, Deserializer, EnumAccess, IgnoredAny, MapAccess, SeqAccess, VariantAccess, Visitor};

#[cfg(not(miri))]
std::thread_local! {
    static FAIL_NEXT_STANDARD_VEC_ALLOCATION: Cell<bool> = const { Cell::new(false) };
}

/// Fails one standard allocator request so tests can observe fallible `Vec` growth.
#[cfg(not(miri))]
struct OneShotStandardAllocator;

#[cfg(not(miri))]
fn fail_next_standard_vec_allocation() -> bool {
    FAIL_NEXT_STANDARD_VEC_ALLOCATION
        .try_with(|should_fail| should_fail.replace(false))
        .unwrap_or(false)
}

// SAFETY: successful requests retain the standard system allocator contract, and
// rejected requests return a null pointer without owning or releasing storage.
#[cfg(not(miri))]
unsafe impl GlobalAlloc for OneShotStandardAllocator {
    unsafe fn alloc(&self, layout: StdLayout) -> *mut u8 {
        if fail_next_standard_vec_allocation() {
            return core::ptr::null_mut();
        }
        // SAFETY: the caller supplies a valid nonzero allocation layout.
        unsafe { StdSystem.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: StdLayout) -> *mut u8 {
        if fail_next_standard_vec_allocation() {
            return core::ptr::null_mut();
        }
        // SAFETY: the caller supplies a valid nonzero allocation layout.
        unsafe { StdSystem.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: StdLayout, new_size: usize) -> *mut u8 {
        if fail_next_standard_vec_allocation() {
            return core::ptr::null_mut();
        }
        // SAFETY: the caller supplies the original layout and valid new size.
        unsafe { StdSystem.realloc(ptr, layout, new_size) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: StdLayout) {
        // SAFETY: pointer and layout identify storage allocated by `StdSystem`.
        unsafe { StdSystem.dealloc(ptr, layout) };
    }
}

#[cfg(not(miri))]
#[global_allocator]
static STANDARD_ALLOCATOR: OneShotStandardAllocator = OneShotStandardAllocator;

fn unlimited() -> DeserializationLimits {
    DeserializationLimits::unlimited()
}

/// A deserializer that directly selects one Serde visitor callback.
enum Visit<'de> {
    Bool(bool),
    I8(i8),
    I16(i16),
    I32(i32),
    I64(i64),
    I128(i128),
    U8(u8),
    U16(u16),
    U32(u32),
    U64(u64),
    U128(u128),
    F32(f32),
    F64(f64),
    Char(char),
    Str(&'de str),
    BorrowedStr(&'de str),
    String(String),
    Bytes(&'de [u8]),
    BorrowedBytes(&'de [u8]),
    ByteBuf(Vec<u8>),
    None,
    Some(Box<Self>),
    Unit,
    Newtype(Box<Self>),
    Seq(Vec<Self>),
    Map(Vec<(Self, Self)>),
}

impl<'de> Deserializer<'de> for Visit<'de> {
    type Error = ValueError;

    fn deserialize_any<V>(self, visitor: V) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        match self {
            Self::Bool(value) => visitor.visit_bool(value),
            Self::I8(value) => visitor.visit_i8(value),
            Self::I16(value) => visitor.visit_i16(value),
            Self::I32(value) => visitor.visit_i32(value),
            Self::I64(value) => visitor.visit_i64(value),
            Self::I128(value) => visitor.visit_i128(value),
            Self::U8(value) => visitor.visit_u8(value),
            Self::U16(value) => visitor.visit_u16(value),
            Self::U32(value) => visitor.visit_u32(value),
            Self::U64(value) => visitor.visit_u64(value),
            Self::U128(value) => visitor.visit_u128(value),
            Self::F32(value) => visitor.visit_f32(value),
            Self::F64(value) => visitor.visit_f64(value),
            Self::Char(value) => visitor.visit_char(value),
            Self::Str(value) => visitor.visit_str(value),
            Self::BorrowedStr(value) => visitor.visit_borrowed_str(value),
            Self::String(value) => visitor.visit_string(value),
            Self::Bytes(value) => visitor.visit_bytes(value),
            Self::BorrowedBytes(value) => visitor.visit_borrowed_bytes(value),
            Self::ByteBuf(value) => visitor.visit_byte_buf(value),
            Self::None => visitor.visit_none(),
            Self::Some(value) => visitor.visit_some(*value),
            Self::Unit => visitor.visit_unit(),
            Self::Newtype(value) => visitor.visit_newtype_struct(*value),
            Self::Seq(values) => visitor.visit_seq(VisitSeq(values.into_iter())),
            Self::Map(entries) => visitor.visit_map(VisitMap {
                entries: entries.into_iter(),
                value: None,
            }),
        }
    }

    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
        bytes byte_buf option unit unit_struct newtype_struct seq tuple tuple_struct
        map struct enum identifier ignored_any
    }
}

struct VisitSeq<'de>(std::vec::IntoIter<Visit<'de>>);

impl<'de> SeqAccess<'de> for VisitSeq<'de> {
    type Error = ValueError;

    fn next_element_seed<T>(&mut self, seed: T) -> Result<Option<T::Value>, Self::Error>
    where
        T: DeserializeSeed<'de>,
    {
        self.0.next().map(|value| seed.deserialize(value)).transpose()
    }

    fn size_hint(&self) -> Option<usize> {
        Some(self.0.len())
    }
}

struct VisitMap<'de> {
    entries: std::vec::IntoIter<(Visit<'de>, Visit<'de>)>,
    value: Option<Visit<'de>>,
}

impl<'de> MapAccess<'de> for VisitMap<'de> {
    type Error = ValueError;

    fn next_key_seed<K>(&mut self, seed: K) -> Result<Option<K::Value>, Self::Error>
    where
        K: DeserializeSeed<'de>,
    {
        let Some((key, value)) = self.entries.next() else {
            return Ok(None);
        };
        self.value = Some(value);
        seed.deserialize(key).map(Some)
    }

    fn next_value_seed<V>(&mut self, seed: V) -> Result<V::Value, Self::Error>
    where
        V: DeserializeSeed<'de>,
    {
        seed.deserialize(self.value.take().unwrap())
    }

    fn size_hint(&self) -> Option<usize> {
        Some(self.entries.len())
    }
}

struct ByteBufDeserializer(Vec<u8>);

impl<'de> Deserializer<'de> for ByteBufDeserializer {
    type Error = ValueError;

    fn deserialize_any<V>(self, visitor: V) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        visitor.visit_byte_buf(self.0)
    }

    fn deserialize_bytes<V>(self, visitor: V) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        visitor.visit_byte_buf(self.0)
    }

    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
        byte_buf option unit unit_struct newtype_struct seq tuple tuple_struct map struct
        enum identifier ignored_any
    }
}

struct UnitOptionDeserializer;

impl<'de> Deserializer<'de> for UnitOptionDeserializer {
    type Error = ValueError;

    fn deserialize_any<V>(self, visitor: V) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        visitor.visit_unit()
    }

    fn deserialize_option<V>(self, visitor: V) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        visitor.visit_unit()
    }

    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
        bytes byte_buf unit unit_struct newtype_struct seq tuple tuple_struct map struct
        enum identifier ignored_any
    }
}

struct LateFailingStrDeserializer;

impl<'de> Deserializer<'de> for LateFailingStrDeserializer {
    type Error = ValueError;

    fn deserialize_any<V>(self, _visitor: V) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        Err(serde::de::Error::custom("late failure"))
    }

    fn deserialize_str<V>(self, visitor: V) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        let _ = visitor.visit_str::<ValueError>("replacement")?;
        Err(serde::de::Error::custom("late failure"))
    }

    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char string
        bytes byte_buf option unit unit_struct newtype_struct seq tuple tuple_struct
        map struct enum identifier ignored_any
    }
}

/// Supplies a fixed sequence and can report an access error after its values.
struct ScriptedSequence<'de> {
    values: std::vec::IntoIter<Visit<'de>>,
    fail_after_values: bool,
    hint: Option<usize>,
}

impl<'de> ScriptedSequence<'de> {
    fn new(values: impl IntoIterator<Item = Visit<'de>>, hint: Option<usize>) -> Self {
        Self {
            values: values.into_iter().collect::<Vec<_>>().into_iter(),
            fail_after_values: false,
            hint,
        }
    }

    fn failing_after(values: impl IntoIterator<Item = Visit<'de>>, hint: Option<usize>) -> Self {
        Self {
            values: values.into_iter().collect::<Vec<_>>().into_iter(),
            fail_after_values: true,
            hint,
        }
    }
}

impl<'de> SeqAccess<'de> for ScriptedSequence<'de> {
    type Error = ValueError;

    fn next_element_seed<T>(&mut self, seed: T) -> Result<Option<T::Value>, Self::Error>
    where
        T: DeserializeSeed<'de>,
    {
        if let Some(value) = self.values.next() {
            return seed.deserialize(value).map(Some);
        }
        if core::mem::take(&mut self.fail_after_values) {
            return Err(serde::de::Error::custom("scripted sequence access failed"));
        }
        Ok(None)
    }

    fn size_hint(&self) -> Option<usize> {
        self.hint
    }
}

std::thread_local! {
    static LOCAL_ARRAY_DROPS: Cell<usize> = const { Cell::new(0) };
}

/// Records drops of array elements decoded during a failing sequence.
#[derive(Debug)]
struct LocalArrayDropProbe;

impl Drop for LocalArrayDropProbe {
    fn drop(&mut self) {
        LOCAL_ARRAY_DROPS.set(LOCAL_ARRAY_DROPS.get() + 1);
    }
}

impl<'de, A> LocalDeserializeIn<'de, A> for LocalArrayDropProbe
where
    A: Allocator + Clone,
{
    fn deserialize_in<D>(arena: &'de LocalArena<A>, deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        <u8 as LocalDeserializeIn<'de, A>>::deserialize_in(arena, deserializer).map(|_| Self)
    }
}

#[test]
fn local_primitive_pointer_cow_and_seed_adapters_cover_callbacks() {
    let arena = LocalArena::new();

    macro_rules! value {
        ($ty:ty, $deserializer:expr, $expected:expr) => {{
            let actual = <$ty as LocalDeserializeIn<'_, _>>::deserialize_in(&arena, $deserializer).unwrap();
            assert_eq!(actual, $expected);
        }};
    }

    value!((), serde::de::value::UnitDeserializer::<ValueError>::new(), ());
    value!(bool, BoolDeserializer::<ValueError>::new(true), true);
    value!(char, Visit::Char('x'), 'x');
    value!(i8, Visit::I8(-1), -1);
    value!(i16, Visit::I16(-2), -2);
    value!(i32, Visit::I32(-3), -3);
    value!(i64, Visit::I64(-4), -4);
    value!(i128, Visit::I128(-5), -5);
    value!(isize, Visit::I64(-6), -6);
    value!(u8, Visit::U8(1), 1);
    value!(u16, Visit::U16(2), 2);
    value!(u32, Visit::U32(3), 3);
    value!(u64, Visit::U64(4), 4);
    value!(u128, Visit::U128(5), 5);
    value!(usize, Visit::U64(6), 6);
    value!(f32, Visit::F32(1.5), 1.5);
    value!(f64, Visit::F64(2.5), 2.5);
    value!(&str, Visit::BorrowedStr("borrowed"), "borrowed");
    value!(Option<u64>, UnitOptionDeserializer, None);
    value!(Option<u64>, Visit::None, None);
    value!(Option<u64>, Visit::Some(Box::new(Visit::U64(7))), Some(7));

    let cow: LocalCow<'_, str> = LocalCow::deserialize_in(&arena, BorrowedStrDeserializer::<ValueError>::new("borrowed")).unwrap();
    assert!(cow.is_borrowed());
    let cow: LocalCow<'_, str> = LocalCow::deserialize_in(&arena, StrDeserializer::<ValueError>::new("copied")).unwrap();
    assert!(cow.is_owned());
    let cow: LocalCow<'_, str> = LocalCow::deserialize_in(&arena, StringDeserializer::<ValueError>::new("owned".to_owned())).unwrap();
    assert!(cow.is_owned());
    assert_eq!(&*cow, "owned");

    let bytes: LocalCow<'_, [u8]> = LocalCow::deserialize_in(&arena, BorrowedBytesDeserializer::<ValueError>::new(&[1, 2])).unwrap();
    assert!(bytes.is_borrowed());
    let bytes: LocalCow<'_, [u8]> =
        LocalCow::deserialize_in(&arena, serde::de::value::BytesDeserializer::<ValueError>::new(&[3, 4])).unwrap();
    assert!(bytes.is_owned());
    let bytes: LocalCow<'_, [u8]> = LocalCow::deserialize_in(&arena, ByteBufDeserializer(vec![5, 6])).unwrap();
    assert!(bytes.is_owned());
    assert_eq!(&*bytes, &[5, 6]);
    let bytes: LocalCow<'_, [u8]> = LocalCow::deserialize_in(&arena, SeqDeserializer::<_, ValueError>::new([7_u8, 8].into_iter())).unwrap();
    assert_eq!(&*bytes, &[7, 8]);

    for text in [
        LocalBox::<str>::deserialize_in(&arena, BorrowedStrDeserializer::<ValueError>::new("box")).unwrap(),
        LocalBox::<str>::deserialize_in(&arena, StrDeserializer::<ValueError>::new("box")).unwrap(),
        LocalBox::<str>::deserialize_in(&arena, StringDeserializer::<ValueError>::new("box".to_owned())).unwrap(),
    ] {
        assert_eq!(text.as_str(), "box");
    }
    for text in [
        LocalRc::<str>::deserialize_in(&arena, BorrowedStrDeserializer::<ValueError>::new("rc")).unwrap(),
        LocalRc::<str>::deserialize_in(&arena, StrDeserializer::<ValueError>::new("rc")).unwrap(),
        LocalRc::<str>::deserialize_in(&arena, StringDeserializer::<ValueError>::new("rc".to_owned())).unwrap(),
    ] {
        assert_eq!(text.as_str(), "rc");
    }
    for text in [
        multitude::strings::LocalString::deserialize_in(&arena, BorrowedStrDeserializer::<ValueError>::new("string")).unwrap(),
        multitude::strings::LocalString::deserialize_in(&arena, StrDeserializer::<ValueError>::new("string")).unwrap(),
        multitude::strings::LocalString::deserialize_in(&arena, StringDeserializer::<ValueError>::new("string".to_owned())).unwrap(),
    ] {
        assert_eq!(text.as_str(), "string");
    }

    let seed = LocalDeserializeSeed::<u64>::default();
    assert_eq!(seed.deserialize(U64Deserializer::<ValueError>::new(9)).unwrap(), 9);
    let seed = LocalDeserializeInSeed::<u64, _>::new(&arena);
    assert!(format!("{seed:?}").contains("LocalDeserializeInSeed"));
    assert_eq!(seed.deserialize(U64Deserializer::<ValueError>::new(10)).unwrap(), 10);
}

#[test]
fn local_pointer_and_reuse_errors_are_reported_by_public_apis() {
    let arena = LocalArena::new();
    assert!(
        LocalBox::<str>::deserialize_in(&arena, BoolDeserializer::<ValueError>::new(true))
            .unwrap_err()
            .to_string()
            .contains("string")
    );
    assert!(
        LocalRc::<str>::deserialize_in(&arena, BoolDeserializer::<ValueError>::new(true))
            .unwrap_err()
            .to_string()
            .contains("string")
    );
    assert!(
        multitude::strings::LocalString::deserialize_in(&arena, BoolDeserializer::<ValueError>::new(true))
            .unwrap_err()
            .to_string()
            .contains("string")
    );
    assert!(
        LocalCow::<'_, str>::deserialize_in(&arena, BoolDeserializer::<ValueError>::new(true))
            .unwrap_err()
            .to_string()
            .contains("string")
    );
    assert!(
        LocalCow::<'_, [u8]>::deserialize_in(&arena, BoolDeserializer::<ValueError>::new(true))
            .unwrap_err()
            .to_string()
            .contains("byte string")
    );
    assert!(
        <Option<u64> as LocalDeserializeIn<'_, _>>::deserialize_in(&arena, BoolDeserializer::<ValueError>::new(true))
            .unwrap_err()
            .to_string()
            .contains("optional")
    );

    let failing = LocalArena::new_in(FailingAllocator::new(0));
    assert!(LocalBox::<u64, _>::deserialize_in(&failing, U64Deserializer::<ValueError>::new(1)).is_err());
    assert!(LocalRc::<u64, _>::deserialize_in(&failing, U64Deserializer::<ValueError>::new(1)).is_err());
    assert!(LocalBox::<str, _>::deserialize_in(&failing, StrDeserializer::<ValueError>::new("box")).is_err());
    assert!(LocalRc::<str, _>::deserialize_in(&failing, StrDeserializer::<ValueError>::new("rc")).is_err());
    assert!(LocalCow::<'_, str, _>::deserialize_in(&failing, StrDeserializer::<ValueError>::new("cow")).is_err());
    assert!(multitude::strings::LocalString::deserialize_in(&failing, StrDeserializer::<ValueError>::new("string")).is_err());
    assert!(LocalCow::<'_, [u8], _>::deserialize_in(&failing, serde::de::value::BytesDeserializer::<ValueError>::new(&[1, 2])).is_err());
    assert!(LocalCow::<'_, [u8], _>::deserialize_in(&failing, SeqDeserializer::<_, ValueError>::new([1_u8].into_iter())).is_err());
    assert!(LocalBox::<[u64], _>::deserialize_in(&failing, SeqDeserializer::<_, ValueError>::new([1_u64].into_iter())).is_err());
    assert!(LocalRc::<[u64], _>::deserialize_in(&failing, SeqDeserializer::<_, ValueError>::new([1_u64].into_iter())).is_err());

    let mut text = arena.alloc_string_with_capacity(32);
    let pointer = text.as_ptr();
    assert!(text.deserialize_reusing(LateFailingStrDeserializer).is_err());
    assert!(text.is_empty());
    assert_eq!(text.as_ptr(), pointer);
    text.deserialize_reusing(BorrowedStrDeserializer::<ValueError>::new("borrowed"))
        .unwrap();
    text.deserialize_reusing(StringDeserializer::<ValueError>::new("owned".to_owned()))
        .unwrap();
    assert_eq!(text.as_str(), "owned");
    assert!(text.deserialize_reusing(BoolDeserializer::<ValueError>::new(true)).is_err());

    let mut values: LocalVec<'_, u64> = arena.alloc_vec_with_capacity(4);
    values
        .deserialize_reusing(SeqDeserializer::<_, ValueError>::new([1, 2, 3].into_iter()))
        .unwrap();
    assert_eq!(values.as_slice(), &[1, 2, 3]);
    let error = values.deserialize_reusing(BoolDeserializer::<ValueError>::new(true)).unwrap_err();
    assert!(error.to_string().contains("sequence"));
    let limited = DeserializationLimits::unlimited().with_max_sequence_len(0);
    assert!(
        values
            .deserialize_reusing_with_limits(SeqDeserializer::<_, ValueError>::new([1].into_iter()), limited)
            .is_err()
    );

    let failing = LocalArena::new_in(FailingAllocator::new(0));
    let mut text = failing.alloc_string();
    assert!(
        text.deserialize_reusing(StringDeserializer::<ValueError>::new("allocation".to_owned()))
            .is_err()
    );
    assert!(text.is_empty());
    let mut values: LocalVec<'_, u64, _> = failing.alloc_vec();
    assert!(
        values
            .deserialize_reusing(SeqDeserializer::<_, ValueError>::new([1_u64].into_iter()))
            .is_err()
    );
}

#[test]
fn local_sequence_and_container_visitors_report_expected_shapes() {
    let arena = LocalArena::new();

    for error in [
        LocalVec::<u8, _>::deserialize_in(&arena, BoolDeserializer::<ValueError>::new(true))
            .unwrap_err()
            .to_string(),
        LocalBox::<[u8], _>::deserialize_in(&arena, BoolDeserializer::<ValueError>::new(true))
            .unwrap_err()
            .to_string(),
        LocalRc::<[u8], _>::deserialize_in(&arena, BoolDeserializer::<ValueError>::new(true))
            .unwrap_err()
            .to_string(),
        <Vec<u8> as LocalDeserializeIn<'_, _>>::deserialize_in(&arena, BoolDeserializer::<ValueError>::new(true))
            .unwrap_err()
            .to_string(),
        <BTreeSet<u8> as LocalDeserializeIn<'_, _>>::deserialize_in(&arena, BoolDeserializer::<ValueError>::new(true))
            .unwrap_err()
            .to_string(),
    ] {
        assert!(error.contains("a sequence"));
    }

    let error =
        <Result<u8, u8> as LocalDeserializeIn<'_, _>>::deserialize_in(&arena, BoolDeserializer::<ValueError>::new(true)).unwrap_err();
    assert!(error.to_string().contains("enum Result"));

    let error =
        <BTreeMap<u8, u8> as LocalDeserializeIn<'_, _>>::deserialize_in(&arena, BoolDeserializer::<ValueError>::new(true)).unwrap_err();
    assert!(error.to_string().contains("a map"));
}

#[cfg(feature = "serde_json")]
#[test]
fn local_core_container_impls_decode_all_tuple_arities_arrays_and_wrappers() {
    let arena = LocalArena::new();

    macro_rules! tuple {
        ($ty:ty, $json:literal) => {
            let _ = arena.deserialize_json::<$ty, _>($json).unwrap();
            let _: $ty = serde_json::from_str($json).unwrap();
        };
    }

    tuple!((u8,), "[1]");
    tuple!((u8, u8), "[1,2]");
    tuple!((u8, u8, u8), "[1,2,3]");
    tuple!((u8, u8, u8, u8), "[1,2,3,4]");
    tuple!((u8, u8, u8, u8, u8), "[1,2,3,4,5]");
    tuple!((u8, u8, u8, u8, u8, u8), "[1,2,3,4,5,6]");
    tuple!((u8, u8, u8, u8, u8, u8, u8), "[1,2,3,4,5,6,7]");
    tuple!((u8, u8, u8, u8, u8, u8, u8, u8), "[1,2,3,4,5,6,7,8]");
    tuple!((u8, u8, u8, u8, u8, u8, u8, u8, u8), "[1,2,3,4,5,6,7,8,9]");
    tuple!((u8, u8, u8, u8, u8, u8, u8, u8, u8, u8), "[1,2,3,4,5,6,7,8,9,10]");
    tuple!((u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8), "[1,2,3,4,5,6,7,8,9,10,11]");
    tuple!((u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8), "[1,2,3,4,5,6,7,8,9,10,11,12]");
    tuple!(
        (u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8),
        "[1,2,3,4,5,6,7,8,9,10,11,12,13]"
    );
    tuple!(
        (u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8),
        "[1,2,3,4,5,6,7,8,9,10,11,12,13,14]"
    );
    tuple!(
        (u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8),
        "[1,2,3,4,5,6,7,8,9,10,11,12,13,14,15]"
    );
    tuple!(
        (u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8),
        "[1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16]"
    );

    let missing = arena.deserialize_json::<(u8, u8), _>("[1]").unwrap_err();
    assert!(missing.to_string().contains("tuple"));
    assert!(arena.deserialize_json::<[u8; 0], _>("[]").unwrap().is_empty());
    assert_eq!(arena.deserialize_json::<[u8; 3], _>("[1,2,3]").unwrap(), [1, 2, 3]);
    let short = arena.deserialize_json::<[u8; 2], _>("[1]").unwrap_err();
    assert!(short.to_string().contains("array of length 2"));
    let overlong = arena.deserialize_json::<[u8; 2], _>("[1,2,3]").unwrap_err();
    assert!(overlong.to_string().contains("invalid length 3"));
    assert!(arena.deserialize_json::<[u8; 2], _>("[1,false]").is_err());
    assert!(arena.deserialize_json::<[u8; 1], _>("[false]").is_err());

    assert_eq!(arena.deserialize_json::<Vec<u8>, _>("[1,2,3]").unwrap(), vec![1, 2, 3]);
    assert_eq!(arena.deserialize_json::<Cell<u8>, _>("4").unwrap().get(), 4);
    assert_eq!(arena.deserialize_json::<RefCell<u8>, _>("5").unwrap(), RefCell::new(5));
    assert_eq!(arena.deserialize_json::<Reverse<u8>, _>("6").unwrap(), Reverse(6));
    assert_eq!(arena.deserialize_json::<PhantomData<u8>, _>("null").unwrap(), PhantomData);

    let map = arena.deserialize_json::<BTreeMap<&str, u8>, _>(r#"{"b":2,"a":1}"#).unwrap();
    assert_eq!(map, BTreeMap::from([("a", 1), ("b", 2)]));
    let set = arena.deserialize_json::<BTreeSet<u8>, _>("[3,1,3]").unwrap();
    assert_eq!(set, BTreeSet::from([1, 3]));
}

#[derive(Clone, Copy)]
struct NeverAllocator;

// SAFETY: allocation always fails, so this allocator never returns a pointer
// or needs to deallocate one.
unsafe impl Allocator for NeverAllocator {
    fn allocate(&self, _layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        Err(AllocError)
    }

    unsafe fn deallocate(&self, _ptr: NonNull<u8>, _layout: Layout) {
        panic!("NeverAllocator never returns an allocation");
    }
}

/// Supplies one value and fails the next standard allocation on the current thread.
#[cfg(not(miri))]
struct FailStandardVecGrowthSequence;

#[cfg(not(miri))]
impl<'de> SeqAccess<'de> for FailStandardVecGrowthSequence {
    type Error = ValueError;

    fn next_element_seed<T>(&mut self, seed: T) -> Result<Option<T::Value>, Self::Error>
    where
        T: DeserializeSeed<'de>,
    {
        let value = seed.deserialize(serde::de::value::U8Deserializer::new(7))?;
        FAIL_NEXT_STANDARD_VEC_ALLOCATION.with(|should_fail| should_fail.set(true));
        Ok(Some(value))
    }
}

#[cfg(not(miri))]
impl<'de> Deserializer<'de> for FailStandardVecGrowthSequence {
    type Error = ValueError;

    fn deserialize_any<V>(self, visitor: V) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        visitor.visit_seq(self)
    }

    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
        bytes byte_buf option unit unit_struct newtype_struct seq tuple tuple_struct
        map struct enum identifier ignored_any
    }
}

#[test]
fn local_vec_incremental_reservation_failure_returns_serde_error() {
    let arena = LocalArena::new_in(FailingAllocator::new(0));
    let result = LocalVec::<u8, _>::deserialize_in(
        &arena,
        seq_visitor_deserializer::<ValueError, _>(ScriptedSequence::new([Visit::U8(1)], None)),
    );

    let error = result.unwrap_err();
    assert!(!error.to_string().is_empty());
}

#[cfg(not(miri))]
#[test]
fn standard_vec_incremental_reservation_failure_returns_serde_error() {
    let arena = LocalArena::new();
    let result = <Vec<u8> as LocalDeserializeIn<'_, _>>::deserialize_in(&arena, FailStandardVecGrowthSequence);

    assert!(!FAIL_NEXT_STANDARD_VEC_ALLOCATION.with(Cell::get));
    let error = result.unwrap_err();
    assert_eq!(
        error.to_string(),
        "memory allocation failed because the memory allocator returned an error"
    );
}

#[test]
fn local_and_shared_slice_visitors_handle_absent_hints_and_reservation_failure() {
    struct Elements {
        has_value: bool,
        hint: Option<usize>,
        calls: Rc<Cell<usize>>,
    }

    impl<'de> SeqAccess<'de> for Elements {
        type Error = ValueError;

        fn next_element_seed<T>(&mut self, seed: T) -> Result<Option<T::Value>, Self::Error>
        where
            T: DeserializeSeed<'de>,
        {
            self.calls.set(self.calls.get() + 1);
            if core::mem::take(&mut self.has_value) {
                seed.deserialize(U64Deserializer::new(7)).map(Some)
            } else {
                Ok(None)
            }
        }

        fn size_hint(&self) -> Option<usize> {
            self.hint
        }
    }

    let local = LocalArena::new_in(NeverAllocator);
    let shared = Arena::new_in(NeverAllocator);
    let calls = Rc::new(Cell::new(0));
    let standard = <Vec<u64> as LocalDeserializeIn<'_, _>>::deserialize_in(
        &local,
        seq_visitor_deserializer::<ValueError, _>(Elements {
            has_value: true,
            hint: None,
            calls: Rc::clone(&calls),
        }),
    )
    .unwrap();
    assert_eq!(standard, [7]);
    let huge_hint = <Vec<u64> as LocalDeserializeIn<'_, _>>::deserialize_in(
        &local,
        seq_visitor_deserializer::<ValueError, _>(Elements {
            has_value: false,
            hint: Some(usize::MAX),
            calls: Rc::clone(&calls),
        }),
    );
    assert!(huge_hint.is_err());
    let value = LocalVec::<u8, _>::deserialize_in(
        &local,
        seq_visitor_deserializer::<ValueError, _>(Elements {
            has_value: false,
            hint: None,
            calls: Rc::clone(&calls),
        }),
    )
    .unwrap();
    assert!(value.is_empty());
    let mut reused = local.alloc_vec::<u8>();
    assert!(
        reused
            .deserialize_reusing(seq_visitor_deserializer::<ValueError, _>(Elements {
                has_value: false,
                hint: Some(usize::MAX),
                calls: Rc::clone(&calls),
            }))
            .is_err()
    );

    for hint in [Some(1), None] {
        calls.set(0);
        let result = LocalBox::<[u8], _>::deserialize_in(
            &local,
            seq_visitor_deserializer::<ValueError, _>(Elements {
                has_value: true,
                hint,
                calls: Rc::clone(&calls),
            }),
        );
        assert!(result.is_err());

        let result = ArenaBox::<[u8], _>::deserialize_in(
            &shared,
            seq_visitor_deserializer::<ValueError, _>(Elements {
                has_value: true,
                hint,
                calls: Rc::clone(&calls),
            }),
        );
        assert!(result.is_err());
    }
}

fn seq_visitor_deserializer<'de, E, S>(sequence: S) -> impl Deserializer<'de, Error = E>
where
    E: serde::de::Error,
    S: SeqAccess<'de, Error = E>,
{
    struct AccessDeserializer<S>(S);

    impl<'de, E, S> Deserializer<'de> for AccessDeserializer<S>
    where
        E: serde::de::Error,
        S: SeqAccess<'de, Error = E>,
    {
        type Error = E;

        fn deserialize_any<V>(self, visitor: V) -> Result<V::Value, Self::Error>
        where
            V: Visitor<'de>,
        {
            visitor.visit_seq(self.0)
        }

        fn deserialize_seq<V>(self, visitor: V) -> Result<V::Value, Self::Error>
        where
            V: Visitor<'de>,
        {
            visitor.visit_seq(self.0)
        }

        serde::forward_to_deserialize_any! {
            bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
            bytes byte_buf option unit unit_struct newtype_struct tuple tuple_struct map
            struct enum identifier ignored_any
        }
    }

    AccessDeserializer(sequence)
}

enum ResultField<'de> {
    U64(u64),
    Str(&'de str),
    Bytes(&'de [u8]),
}

struct ResultDeserializer<'de> {
    field: ResultField<'de>,
    value: u64,
}

impl<'de> Deserializer<'de> for ResultDeserializer<'de> {
    type Error = ValueError;

    fn deserialize_any<V>(self, visitor: V) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        visitor.visit_enum(ResultEnum {
            field: self.field,
            value: self.value,
        })
    }

    fn deserialize_enum<V>(self, _name: &'static str, _variants: &'static [&'static str], visitor: V) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        visitor.visit_enum(ResultEnum {
            field: self.field,
            value: self.value,
        })
    }

    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
        bytes byte_buf option unit unit_struct newtype_struct seq tuple tuple_struct map
        struct identifier ignored_any
    }
}

struct ResultEnum<'de> {
    field: ResultField<'de>,
    value: u64,
}

impl<'de> EnumAccess<'de> for ResultEnum<'de> {
    type Error = ValueError;
    type Variant = ResultVariant;

    fn variant_seed<V>(self, seed: V) -> Result<(V::Value, Self::Variant), Self::Error>
    where
        V: DeserializeSeed<'de>,
    {
        let field = seed.deserialize(ResultFieldDeserializer(self.field))?;
        Ok((field, ResultVariant(self.value)))
    }
}

struct ResultFieldDeserializer<'de>(ResultField<'de>);

impl<'de> Deserializer<'de> for ResultFieldDeserializer<'de> {
    type Error = ValueError;

    fn deserialize_any<V>(self, visitor: V) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        self.deserialize_identifier(visitor)
    }

    fn deserialize_identifier<V>(self, visitor: V) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        match self.0 {
            ResultField::U64(value) => visitor.visit_u64(value),
            ResultField::Str(value) => visitor.visit_str(value),
            ResultField::Bytes(value) => visitor.visit_bytes(value),
        }
    }

    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
        bytes byte_buf option unit unit_struct newtype_struct seq tuple tuple_struct map
        struct enum ignored_any
    }
}

struct ResultVariant(u64);

impl<'de> VariantAccess<'de> for ResultVariant {
    type Error = ValueError;

    fn unit_variant(self) -> Result<(), Self::Error> {
        Err(serde::de::Error::custom("not a unit variant"))
    }

    fn newtype_variant_seed<T>(self, seed: T) -> Result<T::Value, Self::Error>
    where
        T: DeserializeSeed<'de>,
    {
        seed.deserialize(U64Deserializer::new(self.0))
    }

    fn tuple_variant<V>(self, _len: usize, _visitor: V) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        Err(serde::de::Error::custom("not a tuple variant"))
    }

    fn struct_variant<V>(self, _fields: &'static [&'static str], _visitor: V) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        Err(serde::de::Error::custom("not a struct variant"))
    }
}

#[test]
fn local_result_adapter_accepts_serde_identifier_forms_and_reports_invalid_forms() {
    let arena = LocalArena::new();
    for (field, expected) in [
        (ResultField::U64(0), Ok(7)),
        (ResultField::U64(1), Err(7)),
        (ResultField::Str("Ok"), Ok(7)),
        (ResultField::Str("Err"), Err(7)),
        (ResultField::Bytes(b"Ok"), Ok(7)),
        (ResultField::Bytes(b"Err"), Err(7)),
    ] {
        let actual =
            <Result<u64, u64> as LocalDeserializeIn<'_, _>>::deserialize_in(&arena, ResultDeserializer { field, value: 7 }).unwrap();
        assert_eq!(actual, expected);
    }

    for field in [
        ResultField::U64(2),
        ResultField::Str("Other"),
        ResultField::Bytes(b"Other"),
        ResultField::Bytes(&[0xff]),
    ] {
        assert!(<Result<u64, u64> as LocalDeserializeIn<'_, _>>::deserialize_in(&arena, ResultDeserializer { field, value: 0 }).is_err());
    }

    for (field, expected) in [(ResultField::U64(0), Ok(5)), (ResultField::U64(1), Err(5))] {
        let actual =
            <Result<u64, u64> as LocalDeserializeIn<'_, _>>::deserialize_in(&arena, ResultDeserializer { field, value: 5 }).unwrap();
        assert_eq!(actual, expected);
    }
}

#[test]
fn local_sequence_errors_preserve_failures_and_drop_initialized_array_values() {
    let arena = LocalArena::new();

    let error = <LocalCow<'_, [u8]> as LocalDeserializeIn<'_, _>>::deserialize_in(
        &arena,
        seq_visitor_deserializer::<ValueError, _>(ScriptedSequence::failing_after([], None)),
    )
    .unwrap_err();
    assert!(error.to_string().contains("scripted sequence access failed"));

    let error = <[u8; 1] as LocalDeserializeIn<'_, _>>::deserialize_in(
        &arena,
        seq_visitor_deserializer::<ValueError, _>(ScriptedSequence::failing_after([Visit::U8(1)], None)),
    )
    .unwrap_err();
    assert!(error.to_string().contains("scripted sequence access failed"));

    LOCAL_ARRAY_DROPS.set(0);
    let error = <[LocalArrayDropProbe; 2] as LocalDeserializeIn<'_, _>>::deserialize_in(
        &arena,
        seq_visitor_deserializer::<ValueError, _>(ScriptedSequence::failing_after([Visit::U8(7)], None)),
    )
    .unwrap_err();
    assert!(error.to_string().contains("scripted sequence access failed"));
    assert_eq!(LOCAL_ARRAY_DROPS.get(), 1);

    let values = <[LocalArrayDropProbe; 2] as LocalDeserializeIn<'_, _>>::deserialize_in(
        &arena,
        seq_visitor_deserializer::<ValueError, _>(ScriptedSequence::new([Visit::U8(1), Visit::U8(2)], Some(2))),
    )
    .unwrap();
    assert_eq!(LOCAL_ARRAY_DROPS.get(), 1);
    drop(values);
    assert_eq!(LOCAL_ARRAY_DROPS.get(), 3);

    let error = <BTreeSet<u8> as LocalDeserializeIn<'_, _>>::deserialize_in(
        &arena,
        seq_visitor_deserializer::<ValueError, _>(ScriptedSequence::failing_after([Visit::U8(1)], None)),
    )
    .unwrap_err();
    assert!(error.to_string().contains("scripted sequence access failed"));

    let error = <Vec<u8> as LocalDeserializeIn<'_, _>>::deserialize_in(
        &arena,
        seq_visitor_deserializer::<ValueError, _>(ScriptedSequence::failing_after([Visit::U8(1)], None)),
    )
    .unwrap_err();
    assert!(error.to_string().contains("scripted sequence access failed"));

    let failing = LocalArena::new_in(FailingAllocator::new(0));
    assert!(
        <LocalCow<'_, [u8], _> as LocalDeserializeIn<'_, _>>::deserialize_in(
            &failing,
            seq_visitor_deserializer::<ValueError, _>(ScriptedSequence::new([Visit::U8(1)], None)),
        )
        .is_err()
    );

    let mut values: LocalVec<'_, u8, _> = failing.alloc_vec();
    assert!(
        values
            .deserialize_reusing(seq_visitor_deserializer::<ValueError, _>(ScriptedSequence::new(
                [Visit::U8(1)],
                None
            )))
            .is_err()
    );
}

#[cfg(feature = "serde_json")]
#[test]
fn local_derive_custom_decoders_and_untagged_fallback_preserve_payload() {
    fn decode_plus_one<'de, D>(deserializer: D) -> Result<u8, D::Error>
    where
        D: Deserializer<'de>,
    {
        Ok(u8::deserialize(deserializer)? + 1)
    }

    fn decode_plus_two_in<'de, A, D>(_: &'de LocalArena<A>, deserializer: D) -> Result<u8, D::Error>
    where
        A: Allocator + Clone,
        D: Deserializer<'de>,
    {
        Ok(u8::deserialize(deserializer)? + 2)
    }

    fn consume_then_reject<'de, D>(deserializer: D) -> Result<u8, D::Error>
    where
        D: Deserializer<'de>,
    {
        _ = <IgnoredAny as Deserialize>::deserialize(deserializer)?;
        Err(serde::de::Error::custom("first variant rejected"))
    }

    #[derive(Debug, PartialEq, LocalDeserializeIn)]
    struct CustomFields {
        #[serde(deserialize_with = "decode_plus_one")]
        first: u8,
        #[multitude(deserialize_with = "decode_plus_two_in")]
        second: u8,
        ordinary: u8,
    }

    #[derive(Debug, PartialEq, LocalDeserializeIn)]
    #[serde(untagged)]
    enum Fallback {
        Rejected {
            #[serde(deserialize_with = "consume_then_reject")]
            value: u8,
        },
        Accepted {
            value: u8,
        },
    }

    let arena = LocalArena::new();
    let custom = arena
        .deserialize_json::<CustomFields, _>(r#"{"first":4,"second":5,"ordinary":6}"#)
        .unwrap();
    assert_eq!(
        custom,
        CustomFields {
            first: 5,
            second: 7,
            ordinary: 6,
        }
    );

    let fallback = arena.deserialize_json::<Fallback, _>(r#"{"value":7}"#).unwrap();
    assert_eq!(fallback, Fallback::Accepted { value: 7 });
}

#[derive(Debug, PartialEq, Deserialize)]
enum ReplayEnum {
    Unit,
    New(u8),
    Tuple(u8, u16),
    Record { value: u8 },
}

#[derive(Debug, PartialEq, Deserialize)]
struct ReplayRecord {
    value: u8,
}

#[derive(Debug, PartialEq, Deserialize)]
struct ReplayNewtype(u8);

#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct FloatKey32(u32);

impl<'de> Deserialize<'de> for FloatKey32 {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct FloatVisitor;

        impl Visitor<'_> for FloatVisitor {
            type Value = FloatKey32;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("an f32 map key")
            }

            fn visit_f32<E>(self, value: f32) -> Result<Self::Value, E> {
                Ok(FloatKey32(value.to_bits()))
            }
        }

        deserializer.deserialize_f32(FloatVisitor)
    }
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct FloatKey64(u64);

impl<'de> Deserialize<'de> for FloatKey64 {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct FloatVisitor;

        impl Visitor<'_> for FloatVisitor {
            type Value = FloatKey64;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("an f64 map key")
            }

            fn visit_f64<E>(self, value: f64) -> Result<Self::Value, E> {
                Ok(FloatKey64(value.to_bits()))
            }
        }

        deserializer.deserialize_f64(FloatVisitor)
    }
}

struct ReplayBytes(Vec<u8>);

impl<'de> Deserialize<'de> for ReplayBytes {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct BytesVisitor;

        impl<'de> Visitor<'de> for BytesVisitor {
            type Value = ReplayBytes;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("bytes")
            }

            fn visit_bytes<E>(self, value: &[u8]) -> Result<Self::Value, E> {
                Ok(ReplayBytes(value.to_vec()))
            }

            fn visit_borrowed_bytes<E>(self, value: &'de [u8]) -> Result<Self::Value, E> {
                Ok(ReplayBytes(value.to_vec()))
            }

            fn visit_byte_buf<E>(self, value: Vec<u8>) -> Result<Self::Value, E> {
                Ok(ReplayBytes(value))
            }
        }

        deserializer.deserialize_bytes(BytesVisitor)
    }
}

/// Fails while a local enum replay capture descends into nested Serde access.
enum CaptureFailure {
    Some,
    Newtype,
    Sequence,
    MapKey,
    MapValue,
}

/// Deserializer that always reports a source error.
struct SourceFailure;

impl<'de> Deserializer<'de> for SourceFailure {
    type Error = ValueError;

    fn deserialize_any<V>(self, _visitor: V) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        Err(serde::de::Error::custom("source capture failed"))
    }

    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
        bytes byte_buf option unit unit_struct newtype_struct seq tuple tuple_struct
        map struct enum identifier ignored_any
    }
}

impl<'de> Deserializer<'de> for CaptureFailure {
    type Error = ValueError;

    fn deserialize_any<V>(self, visitor: V) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        match self {
            Self::Some => visitor.visit_some(SourceFailure),
            Self::Newtype => visitor.visit_newtype_struct(SourceFailure),
            Self::Sequence => visitor.visit_seq(FailingSequenceAccess),
            Self::MapKey | Self::MapValue => visitor.visit_map(FailingMapAccess {
                fail_value: matches!(self, Self::MapValue),
                key_sent: false,
            }),
        }
    }

    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
        bytes byte_buf option unit unit_struct newtype_struct seq tuple tuple_struct
        map struct enum identifier ignored_any
    }
}

/// Reports an error from the first sequence element access.
struct FailingSequenceAccess;

impl<'de> SeqAccess<'de> for FailingSequenceAccess {
    type Error = ValueError;

    fn next_element_seed<T>(&mut self, _seed: T) -> Result<Option<T::Value>, Self::Error>
    where
        T: DeserializeSeed<'de>,
    {
        Err(serde::de::Error::custom("source capture failed"))
    }
}

/// Reports an error while replay captures a map key or value.
struct FailingMapAccess {
    fail_value: bool,
    key_sent: bool,
}

impl<'de> MapAccess<'de> for FailingMapAccess {
    type Error = ValueError;

    fn next_key_seed<K>(&mut self, seed: K) -> Result<Option<K::Value>, Self::Error>
    where
        K: DeserializeSeed<'de>,
    {
        if self.key_sent || self.fail_value {
            if self.fail_value && !self.key_sent {
                self.key_sent = true;
                return seed.deserialize(BorrowedStrDeserializer::<ValueError>::new("key")).map(Some);
            }
            return Ok(None);
        }
        Err(serde::de::Error::custom("source capture failed"))
    }

    fn next_value_seed<V>(&mut self, _seed: V) -> Result<V::Value, Self::Error>
    where
        V: DeserializeSeed<'de>,
    {
        Err(serde::de::Error::custom("source capture failed"))
    }
}

fn captured<'de>(value: Visit<'de>) -> LocalTaggedContent<'de> {
    LocalTaggedContent::deserialize(value).unwrap()
}

#[test]
fn local_tagged_capture_preserves_nested_source_failures() {
    for failure in [
        CaptureFailure::Some,
        CaptureFailure::Newtype,
        CaptureFailure::Sequence,
        CaptureFailure::MapKey,
        CaptureFailure::MapValue,
    ] {
        let error = LocalTaggedContent::deserialize(failure).unwrap_err();
        assert!(error.to_string().contains("source capture failed"));
    }
}

#[test]
fn local_tagged_capture_replay_and_debug_cover_the_serde_data_model() {
    let error = LocalTaggedContent::deserialize(ResultDeserializer {
        field: ResultField::Str("Ok"),
        value: 1,
    })
    .unwrap_err();
    assert!(error.to_string().contains("a Serde value"));

    let cases: Vec<(LocalTaggedContent<'_>, &str)> = vec![
        (captured(Visit::Bool(true)), "Bool(true)"),
        (captured(Visit::I8(-1)), "I8(-1)"),
        (captured(Visit::I16(-2)), "I16(-2)"),
        (captured(Visit::I32(-3)), "I32(-3)"),
        (captured(Visit::I64(-4)), "I64(-4)"),
        (captured(Visit::I128(-5)), "I128(-5)"),
        (captured(Visit::U8(1)), "U8(1)"),
        (captured(Visit::U16(2)), "U16(2)"),
        (captured(Visit::U32(3)), "U32(3)"),
        (captured(Visit::U64(4)), "U64(4)"),
        (captured(Visit::U128(5)), "U128(5)"),
        (captured(Visit::F32(1.5)), "F32(1.5)"),
        (captured(Visit::F64(2.5)), "F64(2.5)"),
        (captured(Visit::Char('x')), "Char('x')"),
        (captured(Visit::Str("abc")), "String(3)"),
        (captured(Visit::BorrowedStr("abcd")), "Str(4)"),
        (captured(Visit::String("abcde".to_owned())), "String(5)"),
        (captured(Visit::Bytes(&[1, 2])), "ByteBuf(2)"),
        (captured(Visit::BorrowedBytes(&[1, 2, 3])), "Bytes(3)"),
        (captured(Visit::ByteBuf(vec![1, 2, 3, 4])), "ByteBuf(4)"),
        (captured(Visit::None), "None"),
        (captured(Visit::Some(Box::new(Visit::U8(1)))), "Some"),
        (captured(Visit::Unit), "Unit"),
        (captured(Visit::Newtype(Box::new(Visit::U8(1)))), "Newtype"),
        (captured(Visit::Seq(vec![Visit::U8(1)])), "Seq(1)"),
        (captured(Visit::Map(vec![(Visit::BorrowedStr("a"), Visit::U8(1))])), "Map(1)"),
    ];
    for (content, expected) in cases {
        assert_eq!(format!("{content:?}"), expected);
    }

    assert!(bool::deserialize(LocalTaggedContent::Bool(true).into_deserializer::<ValueError>()).unwrap());
    assert_eq!(
        i8::deserialize(LocalTaggedContent::I8(-1).into_deserializer::<ValueError>()).unwrap(),
        -1
    );
    assert_eq!(
        i16::deserialize(LocalTaggedContent::I16(-2).into_deserializer::<ValueError>()).unwrap(),
        -2
    );
    assert_eq!(
        i32::deserialize(LocalTaggedContent::I32(-3).into_deserializer::<ValueError>()).unwrap(),
        -3
    );
    assert_eq!(
        i64::deserialize(LocalTaggedContent::I64(-4).into_deserializer::<ValueError>()).unwrap(),
        -4
    );
    assert_eq!(
        i128::deserialize(LocalTaggedContent::I128(-5).into_deserializer::<ValueError>()).unwrap(),
        -5
    );
    assert_eq!(
        u8::deserialize(LocalTaggedContent::U8(1).into_deserializer::<ValueError>()).unwrap(),
        1
    );
    assert_eq!(
        u16::deserialize(LocalTaggedContent::U16(2).into_deserializer::<ValueError>()).unwrap(),
        2
    );
    assert_eq!(
        u32::deserialize(LocalTaggedContent::U32(3).into_deserializer::<ValueError>()).unwrap(),
        3
    );
    assert_eq!(
        u64::deserialize(LocalTaggedContent::U64(4).into_deserializer::<ValueError>()).unwrap(),
        4
    );
    assert_eq!(
        u128::deserialize(LocalTaggedContent::U128(5).into_deserializer::<ValueError>()).unwrap(),
        5
    );
    assert_eq!(
        f32::deserialize(LocalTaggedContent::F32(1.5).into_deserializer::<ValueError>()).unwrap(),
        1.5
    );
    assert_eq!(
        f64::deserialize(LocalTaggedContent::F64(2.5).into_deserializer::<ValueError>()).unwrap(),
        2.5
    );
    assert_eq!(
        char::deserialize(LocalTaggedContent::Char('x').into_deserializer::<ValueError>()).unwrap(),
        'x'
    );
    assert_eq!(
        String::deserialize(LocalTaggedContent::String("owned".to_owned()).into_deserializer::<ValueError>()).unwrap(),
        "owned"
    );
    assert_eq!(
        <&str>::deserialize(LocalTaggedContent::Str("borrowed").into_deserializer::<ValueError>()).unwrap(),
        "borrowed"
    );
    assert_eq!(
        ReplayBytes::deserialize(LocalTaggedContent::ByteBuf(vec![1, 2]).into_deserializer::<ValueError>())
            .unwrap()
            .0,
        [1, 2]
    );
    assert_eq!(
        ReplayBytes::deserialize(LocalTaggedContent::Bytes(&[3, 4]).into_deserializer::<ValueError>())
            .unwrap()
            .0,
        [3, 4]
    );
    assert_eq!(
        Option::<u8>::deserialize(LocalTaggedContent::missing_field_deserializer::<ValueError>("data")).unwrap(),
        None
    );
    assert_eq!(
        Option::<u8>::deserialize(LocalTaggedContent::None.into_deserializer::<ValueError>()).unwrap(),
        None
    );
    assert_eq!(
        Option::<u8>::deserialize(LocalTaggedContent::Unit.into_deserializer::<ValueError>()).unwrap(),
        None
    );
    assert_eq!(
        Option::<u8>::deserialize(LocalTaggedContent::Some(Box::new(LocalTaggedContent::U8(6))).into_deserializer::<ValueError>()).unwrap(),
        Some(6)
    );
    assert_eq!(
        Option::<u8>::deserialize(LocalTaggedContent::U8(7).into_deserializer::<ValueError>()).unwrap(),
        Some(7)
    );
    assert_eq!(
        <()>::deserialize(LocalTaggedContent::Unit.into_deserializer::<ValueError>()).unwrap(),
        ()
    );
    assert_eq!(
        ReplayNewtype::deserialize(LocalTaggedContent::Newtype(Box::new(LocalTaggedContent::U8(8))).into_deserializer::<ValueError>())
            .unwrap(),
        ReplayNewtype(8)
    );
    assert_eq!(
        ReplayNewtype::deserialize(LocalTaggedContent::U8(9).into_deserializer::<ValueError>()).unwrap(),
        ReplayNewtype(9)
    );
    assert!(
        IgnoredAny::deserialize(LocalTaggedContent::Some(Box::new(LocalTaggedContent::U8(10))).into_deserializer::<ValueError>()).is_ok()
    );
    assert!(
        IgnoredAny::deserialize(LocalTaggedContent::Newtype(Box::new(LocalTaggedContent::U8(11))).into_deserializer::<ValueError>())
            .is_ok()
    );
    assert!(IgnoredAny::deserialize(LocalTaggedContent::Seq(vec![LocalTaggedContent::U8(12)]).into_deserializer::<ValueError>()).is_ok());

    let sequence = LocalTaggedContent::Seq(vec![LocalTaggedContent::U8(1), LocalTaggedContent::U16(2)]);
    assert_eq!(Vec::<u16>::deserialize(sequence.into_deserializer::<ValueError>()).unwrap(), [1, 2]);
    let tuple = LocalTaggedContent::Seq(vec![LocalTaggedContent::U8(1), LocalTaggedContent::U16(2)]);
    assert_eq!(<(u8, u16)>::deserialize(tuple.into_deserializer::<ValueError>()).unwrap(), (1, 2));
    let tuple_struct = LocalTaggedContent::Seq(vec![LocalTaggedContent::U8(1), LocalTaggedContent::U16(2)]);
    #[derive(Deserialize, Debug, PartialEq)]
    struct ReplayTuple(u8, u16);
    assert_eq!(
        ReplayTuple::deserialize(tuple_struct.into_deserializer::<ValueError>()).unwrap(),
        ReplayTuple(1, 2)
    );
    let record = LocalTaggedContent::Map(vec![(LocalTaggedContent::Str("value"), LocalTaggedContent::U8(7))]);
    assert_eq!(
        ReplayRecord::deserialize(record.into_deserializer::<ValueError>()).unwrap(),
        ReplayRecord { value: 7 }
    );
    let sequence_record = LocalTaggedContent::Seq(vec![LocalTaggedContent::U8(8)]);
    assert_eq!(
        ReplayRecord::deserialize(sequence_record.into_deserializer::<ValueError>()).unwrap(),
        ReplayRecord { value: 8 }
    );
    let map = LocalTaggedContent::Map(vec![(LocalTaggedContent::Str("9"), LocalTaggedContent::U8(10))]);
    assert_eq!(
        BTreeMap::<u8, u8>::deserialize(map.into_deserializer::<ValueError>()).unwrap(),
        BTreeMap::from([(9, 10)])
    );

    assert_eq!(
        ReplayEnum::deserialize(LocalTaggedContent::Str("Unit").into_deserializer::<ValueError>()).unwrap(),
        ReplayEnum::Unit
    );
    assert_eq!(
        ReplayEnum::deserialize(
            LocalTaggedContent::Map(vec![(LocalTaggedContent::Str("New"), LocalTaggedContent::U8(7))]).into_deserializer::<ValueError>()
        )
        .unwrap(),
        ReplayEnum::New(7)
    );
    assert_eq!(
        ReplayEnum::deserialize(
            LocalTaggedContent::Map(vec![(
                LocalTaggedContent::Str("Tuple"),
                LocalTaggedContent::Seq(vec![LocalTaggedContent::U8(1), LocalTaggedContent::U16(2)])
            )])
            .into_deserializer::<ValueError>()
        )
        .unwrap(),
        ReplayEnum::Tuple(1, 2)
    );
    assert_eq!(
        ReplayEnum::deserialize(
            LocalTaggedContent::Map(vec![(
                LocalTaggedContent::Str("Record"),
                LocalTaggedContent::Map(vec![(LocalTaggedContent::Str("value"), LocalTaggedContent::U8(4))])
            )])
            .into_deserializer::<ValueError>()
        )
        .unwrap(),
        ReplayEnum::Record { value: 4 }
    );
}

struct ConsumeFirst;

impl<'de> Visitor<'de> for ConsumeFirst {
    type Value = ();

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("one consumed sequence item")
    }

    fn visit_seq<S>(self, mut sequence: S) -> Result<Self::Value, S::Error>
    where
        S: SeqAccess<'de>,
    {
        assert!(sequence.next_element::<IgnoredAny>()?.is_some());
        Ok(())
    }
}

struct ConsumeNoMap;

impl<'de> Visitor<'de> for ConsumeNoMap {
    type Value = ();

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("an unconsumed map")
    }

    fn visit_map<M>(self, map: M) -> Result<Self::Value, M::Error>
    where
        M: MapAccess<'de>,
    {
        assert_eq!(map.size_hint(), Some(1));
        Ok(())
    }
}

struct ConsumePendingValueOnly;

impl<'de> Visitor<'de> for ConsumePendingValueOnly {
    type Value = ();

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("one map key")
    }

    fn visit_map<M>(self, mut map: M) -> Result<Self::Value, M::Error>
    where
        M: MapAccess<'de>,
    {
        assert!(map.next_key::<IgnoredAny>()?.is_some());
        Ok(())
    }
}

#[test]
fn local_tagged_replay_reports_shape_and_consumption_errors() {
    let missing = LocalTaggedContent::missing_field_deserializer::<ValueError>("data");
    assert!(u8::deserialize(missing).is_err());

    assert!(Vec::<u8>::deserialize(LocalTaggedContent::Unit.into_deserializer::<ValueError>()).is_err());
    _ = <(u8,)>::deserialize(LocalTaggedContent::Seq(vec![LocalTaggedContent::Bool(true)]).into_deserializer::<ValueError>()).unwrap_err();
    assert!(<(u8,)>::deserialize(LocalTaggedContent::Unit.into_deserializer::<ValueError>()).is_err());
    assert!(ReplayRecord::deserialize(LocalTaggedContent::Unit.into_deserializer::<ValueError>()).is_err());
    assert!(BTreeMap::<String, u8>::deserialize(LocalTaggedContent::Unit.into_deserializer::<ValueError>()).is_err());
    assert!(ReplayEnum::deserialize(LocalTaggedContent::U8(1).into_deserializer::<ValueError>()).is_err());
    assert!(
        LocalTaggedContent::Seq(vec![LocalTaggedContent::U8(1), LocalTaggedContent::U8(2)])
            .into_deserializer::<ValueError>()
            .deserialize_seq(ConsumeFirst)
            .unwrap_err()
            .to_string()
            .contains("trailing elements")
    );
    assert!(
        LocalTaggedContent::Map(vec![(LocalTaggedContent::Str("key"), LocalTaggedContent::U8(1))])
            .into_deserializer::<ValueError>()
            .deserialize_map(ConsumeNoMap)
            .unwrap_err()
            .to_string()
            .contains("trailing entries")
    );
    assert!(
        LocalTaggedContent::Map(vec![(LocalTaggedContent::Str("key"), LocalTaggedContent::U8(1))])
            .into_deserializer::<ValueError>()
            .deserialize_map(ConsumePendingValueOnly)
            .unwrap_err()
            .to_string()
            .contains("trailing entries")
    );

    assert!(
        ReplayEnum::deserialize(
            LocalTaggedContent::Map(vec![(LocalTaggedContent::Str("Unit"), LocalTaggedContent::U8(1))]).into_deserializer::<ValueError>()
        )
        .is_err()
    );
    assert!(ReplayEnum::deserialize(LocalTaggedContent::Str("New").into_deserializer::<ValueError>()).is_err());
    assert!(
        ReplayEnum::deserialize(
            LocalTaggedContent::Map(vec![(LocalTaggedContent::Str("Tuple"), LocalTaggedContent::Unit)]).into_deserializer::<ValueError>()
        )
        .is_err()
    );
    assert!(
        ReplayEnum::deserialize(
            LocalTaggedContent::Map(vec![(LocalTaggedContent::Str("Record"), LocalTaggedContent::Unit)]).into_deserializer::<ValueError>()
        )
        .is_err()
    );
    assert!(<(u8,)>::deserialize(LocalTaggedContent::missing_field_deserializer::<ValueError>("item")).is_err());
    _ = ReplayNewtype::deserialize(LocalTaggedContent::missing_field_deserializer::<ValueError>("newtype")).unwrap_err();
    assert!(ReplayRecord::deserialize(LocalTaggedContent::missing_field_deserializer::<ValueError>("record")).is_err());
    assert!(BTreeMap::<String, u8>::deserialize(LocalTaggedContent::missing_field_deserializer::<ValueError>("map")).is_err());
    assert!(ReplayEnum::deserialize(LocalTaggedContent::missing_field_deserializer::<ValueError>("enum")).is_err());
    assert!(Vec::<u8>::deserialize(LocalTaggedContent::missing_field_deserializer::<ValueError>("sequence")).is_err());
    assert!(ReplayEnum::deserialize(LocalTaggedContent::Map(Vec::new()).into_deserializer::<ValueError>()).is_err());
    assert!(
        ReplayEnum::deserialize(
            LocalTaggedContent::Map(vec![
                (LocalTaggedContent::Str("Unit"), LocalTaggedContent::Unit),
                (LocalTaggedContent::Str("New"), LocalTaggedContent::U8(1)),
            ])
            .into_deserializer::<ValueError>()
        )
        .is_err()
    );
    assert!(ReplayEnum::deserialize(LocalTaggedContent::Str("Unknown").into_deserializer::<ValueError>()).is_err());
    assert!(ReplayEnum::deserialize(LocalTaggedContent::Str("Tuple").into_deserializer::<ValueError>()).is_err());
    assert!(ReplayEnum::deserialize(LocalTaggedContent::Str("Record").into_deserializer::<ValueError>()).is_err());

    let invalid_utf8 = LocalTaggedContent::ByteBuf(vec![0xff]);
    assert!(
        BTreeMap::<u8, u8>::deserialize(
            LocalTaggedContent::Map(vec![(invalid_utf8, LocalTaggedContent::U8(1))]).into_deserializer::<ValueError>()
        )
        .is_err()
    );
    let invalid_utf8 = LocalTaggedContent::Bytes(&[0xff]);
    assert!(
        BTreeMap::<u8, u8>::deserialize(
            LocalTaggedContent::Map(vec![(invalid_utf8, LocalTaggedContent::U8(1))]).into_deserializer::<ValueError>()
        )
        .is_err()
    );
}

#[test]
fn local_tagged_splitting_helpers_enforce_tag_shapes_and_duplicates() {
    let internal = LocalTaggedContent::Map(vec![
        (LocalTaggedContent::Str("kind"), LocalTaggedContent::Str("One")),
        (LocalTaggedContent::Str("value"), LocalTaggedContent::U8(1)),
    ])
    .into_internally_tagged::<ValueError>("kind")
    .unwrap();
    assert_eq!(format!("{:?}", internal.0), "Str(3)");
    assert_eq!(format!("{:?}", internal.1), "Map(1)");
    assert!(
        LocalTaggedContent::Seq(vec![LocalTaggedContent::Str("One"), LocalTaggedContent::U8(1)])
            .into_internally_tagged::<ValueError>("kind")
            .is_ok()
    );
    for content in [
        LocalTaggedContent::Map(vec![]),
        LocalTaggedContent::Seq(vec![]),
        LocalTaggedContent::Unit,
        LocalTaggedContent::Map(vec![
            (LocalTaggedContent::Str("kind"), LocalTaggedContent::Unit),
            (LocalTaggedContent::Str("kind"), LocalTaggedContent::Unit),
        ]),
    ] {
        assert!(content.into_internally_tagged::<ValueError>("kind").is_err());
    }

    let adjacent = LocalTaggedContent::Map(vec![
        (LocalTaggedContent::Str("kind"), LocalTaggedContent::Str("One")),
        (LocalTaggedContent::U64(1), LocalTaggedContent::U8(7)),
        (LocalTaggedContent::Str("ignored"), LocalTaggedContent::Unit),
    ])
    .into_adjacently_tagged::<ValueError>("kind", "data", false)
    .unwrap();
    assert!(adjacent.1.is_some());
    assert!(
        LocalTaggedContent::Map(vec![
            (LocalTaggedContent::U16(0), LocalTaggedContent::Str("One")),
            (LocalTaggedContent::U128(1), LocalTaggedContent::U8(7)),
        ])
        .into_adjacently_tagged::<ValueError>("kind", "data", true)
        .is_ok()
    );
    assert!(
        LocalTaggedContent::Seq(vec![LocalTaggedContent::Str("One"), LocalTaggedContent::U8(7)])
            .into_adjacently_tagged::<ValueError>("kind", "data", true)
            .is_ok()
    );
    for key in [
        LocalTaggedContent::String("kind".to_owned()),
        LocalTaggedContent::ByteBuf(b"kind".to_vec()),
        LocalTaggedContent::Bytes(b"kind"),
    ] {
        let (tag, content) = LocalTaggedContent::Map(vec![
            (key, LocalTaggedContent::Str("One")),
            (LocalTaggedContent::Str("data"), LocalTaggedContent::U8(7)),
        ])
        .into_adjacently_tagged::<ValueError>("kind", "data", true)
        .unwrap();
        assert_eq!(format!("{tag:?}"), "Str(3)");
        assert!(matches!(content, Some(LocalTaggedContent::U8(7))));
    }
    assert!(
        LocalTaggedContent::Map(vec![
            (LocalTaggedContent::Str("kind"), LocalTaggedContent::Str("One")),
            (LocalTaggedContent::Bool(true), LocalTaggedContent::Unit),
        ])
        .into_adjacently_tagged::<ValueError>("kind", "data", false)
        .is_ok()
    );
    for content in [
        LocalTaggedContent::Unit,
        LocalTaggedContent::Seq(vec![]),
        LocalTaggedContent::Seq(vec![LocalTaggedContent::Unit]),
        LocalTaggedContent::Seq(vec![LocalTaggedContent::Unit, LocalTaggedContent::Unit, LocalTaggedContent::Unit]),
        LocalTaggedContent::Map(vec![]),
        LocalTaggedContent::Map(vec![
            (LocalTaggedContent::Str("kind"), LocalTaggedContent::Unit),
            (LocalTaggedContent::U64(0), LocalTaggedContent::Unit),
        ]),
        LocalTaggedContent::Map(vec![
            (LocalTaggedContent::Str("kind"), LocalTaggedContent::Unit),
            (LocalTaggedContent::Str("data"), LocalTaggedContent::Unit),
            (LocalTaggedContent::U64(1), LocalTaggedContent::Unit),
        ]),
        LocalTaggedContent::Map(vec![
            (LocalTaggedContent::Str("kind"), LocalTaggedContent::Unit),
            (LocalTaggedContent::Str("unknown"), LocalTaggedContent::Unit),
        ]),
        LocalTaggedContent::Map(vec![
            (LocalTaggedContent::Str("kind"), LocalTaggedContent::Unit),
            (LocalTaggedContent::Bool(true), LocalTaggedContent::Unit),
        ]),
    ] {
        assert!(content.into_adjacently_tagged::<ValueError>("kind", "data", true).is_err());
    }

    assert!(LocalTaggedContent::Unit.into_internally_tagged_unit::<ValueError>(true).is_ok());
    assert!(
        LocalTaggedContent::Seq(vec![])
            .into_internally_tagged_unit::<ValueError>(true)
            .is_ok()
    );
    assert!(
        LocalTaggedContent::Seq(vec![LocalTaggedContent::Unit])
            .into_internally_tagged_unit::<ValueError>(true)
            .is_err()
    );
    assert!(
        LocalTaggedContent::Map(vec![])
            .into_internally_tagged_unit::<ValueError>(true)
            .is_ok()
    );
    assert!(
        LocalTaggedContent::Map(vec![(LocalTaggedContent::Str("unknown"), LocalTaggedContent::Unit)])
            .into_internally_tagged_unit::<ValueError>(false)
            .is_ok()
    );
    assert!(
        LocalTaggedContent::Map(vec![(LocalTaggedContent::Str("unknown"), LocalTaggedContent::Unit)])
            .into_internally_tagged_unit::<ValueError>(true)
            .is_err()
    );
    for key in [
        LocalTaggedContent::String("unknown".to_owned()),
        LocalTaggedContent::ByteBuf(b"unknown".to_vec()),
        LocalTaggedContent::Bytes(b"unknown"),
    ] {
        assert!(
            LocalTaggedContent::Map(vec![(key, LocalTaggedContent::Unit)])
                .into_internally_tagged_unit::<ValueError>(true)
                .is_err()
        );
    }
    assert!(
        LocalTaggedContent::Map(vec![(LocalTaggedContent::Bool(true), LocalTaggedContent::Unit)])
            .into_internally_tagged_unit::<ValueError>(true)
            .is_err()
    );
    assert!(
        LocalTaggedContent::Bool(true)
            .into_internally_tagged_unit::<ValueError>(true)
            .is_err()
    );
}

#[test]
fn local_tagged_numeric_and_boolean_map_keys_match_format_scalar_rules() {
    macro_rules! parse_number {
        ($ty:ty, $key:expr, $expected:expr) => {{
            let content = LocalTaggedContent::Map(vec![($key, LocalTaggedContent::U8(1))]);
            let value = BTreeMap::<$ty, u8>::deserialize(content.into_deserializer::<ValueError>()).unwrap();
            assert_eq!(value.get(&$expected), Some(&1));
        }};
    }

    parse_number!(i8, LocalTaggedContent::String("-1".to_owned()), -1);
    parse_number!(i16, LocalTaggedContent::Str("2"), 2);
    parse_number!(i32, LocalTaggedContent::ByteBuf(b"3".to_vec()), 3);
    parse_number!(i64, LocalTaggedContent::Bytes(b"4"), 4);
    parse_number!(i128, LocalTaggedContent::String("-5".to_owned()), -5);
    parse_number!(u8, LocalTaggedContent::Str("6"), 6);
    parse_number!(u16, LocalTaggedContent::String("7".to_owned()), 7);
    parse_number!(u32, LocalTaggedContent::U32(8), 8);
    parse_number!(u32, LocalTaggedContent::Str("42"), 42);
    parse_number!(u64, LocalTaggedContent::U64(9), 9);
    parse_number!(u128, LocalTaggedContent::U128(10), 10);
    parse_number!(FloatKey32, LocalTaggedContent::Str("1.5"), FloatKey32(1.5_f32.to_bits()));
    parse_number!(FloatKey64, LocalTaggedContent::Str("2.5"), FloatKey64(2.5_f64.to_bits()));
    parse_number!(FloatKey64, LocalTaggedContent::Str("1e2"), FloatKey64(100_f64.to_bits()));
    parse_number!(u8, LocalTaggedContent::Str("0"), 0);
    parse_number!(FloatKey64, LocalTaggedContent::Str("1e+2"), FloatKey64(100_f64.to_bits()));

    for (key, value) in [
        (LocalTaggedContent::String("true".to_owned()), true),
        (LocalTaggedContent::Str("false"), false),
        (LocalTaggedContent::ByteBuf(b"true".to_vec()), true),
        (LocalTaggedContent::Bytes(b"false"), false),
        (LocalTaggedContent::Bool(true), true),
    ] {
        let map = BTreeMap::<bool, u8>::deserialize(
            LocalTaggedContent::Map(vec![(key, LocalTaggedContent::U8(1))]).into_deserializer::<ValueError>(),
        )
        .unwrap();
        assert_eq!(map.get(&value), Some(&1));
    }

    for bad in ["", "-", "+1", "01", "-01", "1.", "1e", "1e+", " 1", "1 "] {
        let result = BTreeMap::<i32, u8>::deserialize(
            LocalTaggedContent::Map(vec![(LocalTaggedContent::Str(bad), LocalTaggedContent::U8(1))]).into_deserializer::<ValueError>(),
        );
        assert!(result.is_err());
    }
    for bad in ["1.", "1e"] {
        assert!(
            BTreeMap::<FloatKey64, u8>::deserialize(
                LocalTaggedContent::Map(vec![(LocalTaggedContent::Str(bad), LocalTaggedContent::U8(1))]).into_deserializer::<ValueError>(),
            )
            .is_err()
        );
    }
    for bad in [
        LocalTaggedContent::Str("TRUE"),
        LocalTaggedContent::String("yes".to_owned()),
        LocalTaggedContent::ByteBuf(b"TRUE".to_vec()),
        LocalTaggedContent::Bytes(b"yes"),
        LocalTaggedContent::ByteBuf(vec![0xff]),
        LocalTaggedContent::Bytes(&[0xff]),
    ] {
        let result = BTreeMap::<bool, u8>::deserialize(
            LocalTaggedContent::Map(vec![(bad, LocalTaggedContent::U8(1))]).into_deserializer::<ValueError>(),
        );
        assert!(result.is_err());
    }
}

#[test]
fn local_tagged_map_keys_support_newtype_option_and_enum_wrappers() {
    #[derive(Debug, PartialEq, Eq, PartialOrd, Ord, LocalDeserializeIn)]
    struct Key(u32);

    #[derive(Debug, PartialEq, Eq, PartialOrd, Ord, LocalDeserializeIn)]
    enum KeyKind {
        Alpha,
        Beta,
    }

    let arena = LocalArena::new();

    for (key, expected) in [
        (LocalTaggedContent::Newtype(Box::new(LocalTaggedContent::Str("7"))), Key(7)),
        (LocalTaggedContent::Str("8"), Key(8)),
    ] {
        let actual = <BTreeMap<Key, u8> as LocalDeserializeIn<'_, _>>::deserialize_in(
            &arena,
            LocalTaggedContent::Map(vec![(key, LocalTaggedContent::U8(1))]).into_deserializer::<ValueError>(),
        )
        .unwrap();
        assert_eq!(actual, BTreeMap::from([(expected, 1)]));
    }

    for (key, expected) in [
        (LocalTaggedContent::None, None),
        (LocalTaggedContent::Unit, None),
        (LocalTaggedContent::Some(Box::new(LocalTaggedContent::Str("9"))), Some(9)),
        (LocalTaggedContent::Str("11"), Some(11)),
    ] {
        let actual = <BTreeMap<Option<u32>, u8> as LocalDeserializeIn<'_, _>>::deserialize_in(
            &arena,
            LocalTaggedContent::Map(vec![(key, LocalTaggedContent::U8(1))]).into_deserializer::<ValueError>(),
        )
        .unwrap();
        assert_eq!(actual, BTreeMap::from([(expected, 1)]));
    }

    let enum_map = <BTreeMap<KeyKind, u8> as LocalDeserializeIn<'_, _>>::deserialize_in(
        &arena,
        LocalTaggedContent::Map(vec![(LocalTaggedContent::Str("Beta"), LocalTaggedContent::U8(4))]).into_deserializer::<ValueError>(),
    )
    .unwrap();
    assert_eq!(enum_map, BTreeMap::from([(KeyKind::Beta, 4)]));
}

#[cfg(feature = "serde_json")]
#[test]
fn local_tagged_json_map_keys_support_newtype_option_and_enum_wrappers() {
    #[derive(Debug, PartialEq, Eq, PartialOrd, Ord, LocalDeserializeIn)]
    struct Key(u32);

    #[derive(Debug, PartialEq, Eq, PartialOrd, Ord, LocalDeserializeIn)]
    enum KeyKind {
        Alpha,
        Beta,
    }

    #[derive(Debug, PartialEq, LocalDeserializeIn)]
    #[serde(tag = "kind")]
    enum Tagged {
        Newtypes { entries: BTreeMap<Key, u8> },
        Enums { entries: BTreeMap<KeyKind, u8> },
    }

    #[derive(Debug, PartialEq, LocalDeserializeIn)]
    #[serde(untagged)]
    enum Untagged {
        Nested { entries: BTreeMap<Option<Key>, u8> },
    }

    let arena = LocalArena::new();
    let tagged = arena
        .deserialize_json::<Tagged, _>(r#"{"kind":"Newtypes","entries":{"1":2}}"#)
        .unwrap();
    assert_eq!(
        tagged,
        Tagged::Newtypes {
            entries: BTreeMap::from([(Key(1), 2)])
        }
    );

    let tagged = arena
        .deserialize_json::<Tagged, _>(r#"{"kind":"Enums","entries":{"Alpha":3}}"#)
        .unwrap();
    assert_eq!(
        tagged,
        Tagged::Enums {
            entries: BTreeMap::from([(KeyKind::Alpha, 3)])
        }
    );

    let untagged = arena.deserialize_json::<Untagged, _>(r#"{"entries":{"5":6}}"#).unwrap();
    assert_eq!(
        untagged,
        Untagged::Nested {
            entries: BTreeMap::from([(Some(Key(5)), 6)])
        }
    );
}

#[cfg(feature = "serde_json")]
#[test]
fn local_internally_tagged_newtype_with_only_skipped_field_decodes_as_unit() {
    fn skipped_default() -> u8 {
        7
    }

    #[derive(Debug, PartialEq, LocalDeserializeIn)]
    #[serde(tag = "kind")]
    enum Tagged {
        Default(#[serde(skip)] u8),
        Custom(#[serde(skip, default = "skipped_default")] u8),
        Value { value: u8 },
    }

    let arena = LocalArena::new();
    assert_eq!(
        arena.deserialize_json::<Tagged, _>(r#"{"kind":"Default"}"#).unwrap(),
        Tagged::Default(0)
    );
    assert_eq!(
        arena.deserialize_json::<Tagged, _>(r#"{"kind":"Custom"}"#).unwrap(),
        Tagged::Custom(7)
    );
}

#[cfg(feature = "serde_json")]
#[test]
fn local_internally_tagged_skipped_newtype_honors_deny_unknown_fields() {
    #[derive(Debug, PartialEq, LocalDeserializeIn)]
    #[serde(tag = "kind", deny_unknown_fields)]
    enum Tagged {
        Skipped(#[serde(skip)] u8),
        Value { value: u8 },
    }

    let arena = LocalArena::new();
    assert_eq!(
        arena.deserialize_json::<Tagged, _>(r#"{"kind":"Skipped"}"#).unwrap(),
        Tagged::Skipped(0)
    );
    assert!(arena.deserialize_json::<Tagged, _>(r#"{"kind":"Skipped","extra":1}"#).is_err());
}

#[cfg(feature = "serde_json")]
#[test]
fn local_tagged_enum_replays_unit_and_sequence_payloads() {
    #[derive(Debug, PartialEq, LocalDeserializeIn)]
    #[serde(tag = "kind", content = "data")]
    enum Adjacent {
        Skipped(#[serde(skip)] u8),
        Record { enabled: bool },
    }

    #[derive(Debug, PartialEq, LocalDeserializeIn)]
    #[serde(untagged)]
    enum Untagged {
        Skipped(#[serde(skip)] u8),
        Value { value: bool },
    }

    let arena = LocalArena::new();
    assert_eq!(
        arena.deserialize_json::<Adjacent, _>(r#"{"kind":"Skipped"}"#).unwrap(),
        Adjacent::Skipped(0)
    );
    assert_eq!(
        arena.deserialize_json::<Adjacent, _>(r#"{"kind":"Record","data":[true]}"#).unwrap(),
        Adjacent::Record { enabled: true }
    );
    assert_eq!(arena.deserialize_json::<Untagged, _>("null").unwrap(), Untagged::Skipped(0));
}

#[cfg(feature = "utf16")]
#[test]
fn local_utf16_adapters_cover_all_string_callbacks() {
    let arena = LocalArena::new();
    for wide in [
        LocalUtf16String::deserialize_in(&arena, BorrowedStrDeserializer::<ValueError>::new("wide")).unwrap(),
        LocalUtf16String::deserialize_in(&arena, StrDeserializer::<ValueError>::new("wide")).unwrap(),
        LocalUtf16String::deserialize_in(&arena, StringDeserializer::<ValueError>::new("wide".to_owned())).unwrap(),
    ] {
        assert_eq!(wide.as_utf16_str(), widestring::utf16str!("wide"));
    }
    for boxed in [
        LocalBox::<Utf16Str>::deserialize_in(&arena, BorrowedStrDeserializer::<ValueError>::new("boxed")).unwrap(),
        LocalBox::<Utf16Str>::deserialize_in(&arena, StrDeserializer::<ValueError>::new("boxed")).unwrap(),
        LocalBox::<Utf16Str>::deserialize_in(&arena, StringDeserializer::<ValueError>::new("boxed".to_owned())).unwrap(),
    ] {
        assert_eq!(boxed.as_widestring_utf16_str(), widestring::utf16str!("boxed"));
    }
    for shared in [
        LocalRc::<Utf16Str>::deserialize_in(&arena, BorrowedStrDeserializer::<ValueError>::new("shared")).unwrap(),
        LocalRc::<Utf16Str>::deserialize_in(&arena, StrDeserializer::<ValueError>::new("shared")).unwrap(),
        LocalRc::<Utf16Str>::deserialize_in(&arena, StringDeserializer::<ValueError>::new("shared".to_owned())).unwrap(),
    ] {
        assert_eq!(shared.as_widestring_utf16_str(), widestring::utf16str!("shared"));
    }
    let boxed = LocalBox::<Utf16Str>::deserialize_in(&arena, StringDeserializer::<ValueError>::new("boxed".to_owned())).unwrap();
    let shared = LocalRc::<Utf16Str>::deserialize_in(&arena, StringDeserializer::<ValueError>::new("shared".to_owned())).unwrap();
    assert!(serde_json::to_string(&boxed).unwrap().contains("boxed"));
    assert!(serde_json::to_string(&shared).unwrap().contains("shared"));
    assert!(LocalUtf16String::deserialize_in(&arena, BoolDeserializer::<ValueError>::new(true)).is_err());
    assert!(LocalBox::<Utf16Str>::deserialize_in(&arena, BoolDeserializer::<ValueError>::new(true)).is_err());
    assert!(LocalRc::<Utf16Str>::deserialize_in(&arena, BoolDeserializer::<ValueError>::new(true)).is_err());

    let failing = LocalArena::new_in(FailingAllocator::new(0));
    assert!(LocalUtf16String::deserialize_in(&failing, StringDeserializer::<ValueError>::new("wide".to_owned())).is_err());
    assert!(LocalBox::<Utf16Str, _>::deserialize_in(&failing, StringDeserializer::<ValueError>::new("boxed".to_owned())).is_err());
    assert!(LocalRc::<Utf16Str, _>::deserialize_in(&failing, StringDeserializer::<ValueError>::new("shared".to_owned())).is_err());
}

#[cfg(feature = "serde_json")]
#[test]
fn local_json_helpers_cover_roots_limits_streaming_allocations_and_errors() {
    let arena = LocalArena::new();
    let value: u64 = arena.deserialize_json("1").unwrap();
    let allocated = arena.deserialize_json_alloc::<u64, _>("2").unwrap();
    assert_eq!((value, *allocated), (1, 2));
    let value: u64 = arena.deserialize_json_with_limits("3", unlimited()).unwrap();
    let allocated = arena.deserialize_json_alloc_with_limits::<u64, _>("4", unlimited()).unwrap();
    assert_eq!((value, *allocated), (3, 4));
    assert!(arena.deserialize_json::<u64, _>("1 trailing").is_err());
    assert!(arena.deserialize_json_alloc::<u64, _>("1 trailing").is_err());
    assert!(arena.deserialize_json_alloc::<u64, _>("true").is_err());
    assert!(arena.deserialize_json_with_limits::<u64, _>("1 trailing", unlimited()).is_err());
    assert!(
        arena
            .deserialize_json_alloc_with_limits::<u64, _>("1 trailing", unlimited())
            .is_err()
    );
    assert!(arena.deserialize_json_alloc_with_limits::<u64, _>("true", unlimited()).is_err());
    assert!(
        arena
            .deserialize_json_with_limits::<LocalBox<[u8]>, _>("[1,2]", DeserializationLimits::unlimited().with_max_sequence_len(1))
            .is_err()
    );

    let failing = LocalArena::new_in(FailingAllocator::new(0));
    assert!(failing.deserialize_json_alloc::<u64, _>("1").is_err());
    assert!(failing.deserialize_json_alloc_with_limits::<u64, _>("1", unlimited()).is_err());

    let mut visited = Vec::new();
    arena.deserialize_json_each("[1,2,3]", |value: u64| visited.push(value)).unwrap();
    assert_eq!(visited, [1, 2, 3]);
    assert!(
        arena
            .deserialize_json_each("1", |_: u64| {})
            .unwrap_err()
            .to_string()
            .contains("sequence")
    );
    assert!(arena.deserialize_json_each("[1] trailing", |_: u64| {}).is_err());
    assert!(
        arena
            .deserialize_json_each_with_limits("[1] trailing", unlimited(), |_: u64| {})
            .is_err()
    );

    visited.clear();
    assert!(
        arena
            .deserialize_json_each_with_limits(
                "[1,2,3]",
                DeserializationLimits::unlimited().with_max_sequence_len(2),
                |value: u64| visited.push(value)
            )
            .is_err()
    );
    assert_eq!(visited, [1, 2]);

    let error = arena
        .try_deserialize_json_each("[1,2,malformed]", |value: u64| {
            visited.push(value);
            if value == 2 { Err("stop") } else { Ok(()) }
        })
        .unwrap_err();
    assert!(matches!(error, JsonEachError::Callback("stop")));
    arena.try_deserialize_json_each("[1]", |_: u64| Result::<(), &str>::Ok(())).unwrap();
    let error = arena
        .try_deserialize_json_each("1", |_: u64| Result::<(), &str>::Ok(()))
        .unwrap_err();
    assert!(error.to_string().contains("sequence"));
    assert!(
        arena
            .try_deserialize_json_each("[1] trailing", |_: u64| Result::<(), &str>::Ok(()))
            .is_err()
    );

    let error = arena
        .try_deserialize_json_each_with_limits(
            "[1,2,3]",
            DeserializationLimits::unlimited().with_max_sequence_len(2),
            |value: u64| -> Result<(), &'static str> {
                visited.push(value);
                if value == 2 { Err("limited stop") } else { Ok(()) }
            },
        )
        .unwrap_err();
    assert!(matches!(error, JsonEachError::Callback("limited stop")));
    assert!(
        arena
            .try_deserialize_json_each_with_limits("[1,2,3]", DeserializationLimits::unlimited().with_max_sequence_len(1), |_: u64| {
                Result::<(), &str>::Ok(())
            })
            .is_err()
    );
    assert!(
        arena
            .try_deserialize_json_each_with_limits("[1] trailing", unlimited(), |_: u64| Result::<(), &str>::Ok(()))
            .is_err()
    );

    let mut values = arena.alloc_vec_with_capacity::<u64>(4);
    let pointer = values.as_ptr();
    values.deserialize_json_reusing("[4,5]").unwrap();
    assert_eq!(values.as_ptr(), pointer);
    assert!(values.deserialize_json_reusing("[1] trailing").is_err());
    assert_eq!(values.as_slice(), &[1]);
    assert!(values.deserialize_json_reusing("[1,false]").is_err());
    assert_eq!(values.as_slice(), &[1]);
    let error = values
        .deserialize_json_reusing_with_limits("[1,2,3]", DeserializationLimits::unlimited().with_max_sequence_len(2))
        .unwrap_err();
    assert!(error.is_limit_exceeded());
    assert_eq!(values.as_slice(), &[1, 2]);
    assert!(values.deserialize_json_reusing_with_limits("[1] trailing", unlimited()).is_err());
}

#[cfg(feature = "serde_json")]
#[test]
fn local_root_helpers_report_inner_errors_and_keep_deserializer_lifetimes_usable() {
    let arena = LocalArena::new();
    let mut input = serde_json::Deserializer::from_str(r#""text""#);
    let error = arena.deserialize::<u64, _>(&mut input).unwrap_err();
    assert!(error.to_string().contains("u64"));
    let mut input = serde_json::Deserializer::from_str("1");
    let allocated = arena.deserialize_alloc::<u64, _>(&mut input).unwrap();
    assert_eq!(*allocated, 1);
    let mut input = serde_json::Deserializer::from_str("2");
    let value = arena.deserialize_with_limits::<u64, _>(&mut input, unlimited()).unwrap();
    assert_eq!(value, 2);
    let mut input = serde_json::Deserializer::from_str("3");
    let allocated = arena.deserialize_alloc_with_limits::<u64, _>(&mut input, unlimited()).unwrap();
    assert_eq!(*allocated, 3);

    let json_alloc = {
        let input = String::from("4");
        arena.deserialize_json_alloc::<u64, _>(&input).unwrap()
    };
    let limited_json_alloc = {
        let input = String::from("5");
        arena.deserialize_json_alloc_with_limits::<u64, _>(&input, unlimited()).unwrap()
    };
    let seed_alloc = {
        let input = String::from("6");
        let mut deserializer = serde_json::Deserializer::from_str(&input);
        arena.deserialize_alloc::<u64, _>(&mut deserializer).unwrap()
    };
    let limited_seed_alloc = {
        let input = String::from("7");
        let mut deserializer = serde_json::Deserializer::from_str(&input);
        arena
            .deserialize_alloc_with_limits::<u64, _>(&mut deserializer, unlimited())
            .unwrap()
    };
    assert_eq!((*json_alloc, *limited_json_alloc, *seed_alloc, *limited_seed_alloc), (4, 5, 6, 7));

    let failing = LocalArena::new_in(FailingAllocator::new(0));
    let mut input = serde_json::Deserializer::from_str("4");
    assert!(failing.deserialize_alloc::<u64, _>(&mut input).is_err());
    let mut input = serde_json::Deserializer::from_str("5");
    assert!(failing.deserialize_alloc_with_limits::<u64, _>(&mut input, unlimited()).is_err());
}

#[test]
fn local_deserialize_in_seed_and_tagged_adapter_debug_are_nonempty() {
    let arena = LocalArena::new();
    let local_seed = LocalDeserializeInSeed::<u64, _>::new(&arena);
    assert!(format!("{local_seed:?}").contains("LocalDeserializeInSeed"));
    let serde_seed = LocalDeserializeSeed::<u64>::new();
    assert!(format!("{serde_seed:?}").contains("LocalDeserializeSeed"));
    let _ = LocalDeserializeInSeed::<u64, _>::new(&arena);
}
