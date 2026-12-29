// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Allocation bounds for User-Agent Serde deserialization under hostile size hints.

#![cfg(not(miri))]

use std::fmt;

use alloc_tracker::{Allocator, Session};
use http_headers::FieldValue;
use http_headers::headers::UserAgentOwned;
use serde::de::{Deserialize, DeserializeSeed, Deserializer, SeqAccess, Visitor};
use serde::forward_to_deserialize_any;

#[global_allocator]
static ALLOCATOR: Allocator<std::alloc::System> = Allocator::system();

#[derive(Debug)]
struct HintError(String);

impl fmt::Display for HintError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for HintError {}

impl serde::de::Error for HintError {
    fn custom<T: fmt::Display>(msg: T) -> Self {
        Self(msg.to_string())
    }
}

struct HostileBytes {
    remaining: usize,
    hint: usize,
}

impl<'de> SeqAccess<'de> for HostileBytes {
    type Error = HintError;

    fn next_element_seed<T: DeserializeSeed<'de>>(&mut self, seed: T) -> Result<Option<T::Value>, Self::Error> {
        if self.remaining == 0 {
            return Ok(None);
        }
        self.remaining -= 1;
        seed.deserialize(serde::de::value::U8Deserializer::new(b'a')).map(Some)
    }

    fn size_hint(&self) -> Option<usize> {
        Some(self.hint)
    }
}

impl<'de> Deserializer<'de> for HostileBytes {
    type Error = HintError;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_seq(self)
    }

    forward_to_deserialize_any! {
        bool i8 i16 i32 i64 u8 u16 u32 u64 f32 f64 char str string bytes byte_buf
        option unit unit_struct newtype_struct seq tuple tuple_struct map struct enum identifier
        ignored_any
    }
}

struct HostileFieldValue {
    stage: u8,
    byte_count: usize,
    byte_hint: usize,
}

impl<'de> SeqAccess<'de> for HostileFieldValue {
    type Error = HintError;

    fn next_element_seed<T: DeserializeSeed<'de>>(&mut self, seed: T) -> Result<Option<T::Value>, Self::Error> {
        let stage = self.stage;
        self.stage += 1;
        match stage {
            0 => seed
                .deserialize(HostileBytes {
                    remaining: self.byte_count,
                    hint: self.byte_hint,
                })
                .map(Some),
            1 => seed.deserialize(serde::de::value::StrDeserializer::new("NonSensitive")).map(Some),
            _ => Ok(None),
        }
    }

    fn size_hint(&self) -> Option<usize> {
        Some(2)
    }
}

impl<'de> Deserializer<'de> for HostileFieldValue {
    type Error = HintError;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_seq(self)
    }

    forward_to_deserialize_any! {
        bool i8 i16 i32 i64 u8 u16 u32 u64 f32 f64 char str string bytes byte_buf
        option unit unit_struct newtype_struct seq tuple tuple_struct map struct enum identifier
        ignored_any
    }
}

struct HostileValues {
    remaining: usize,
    reported: usize,
    byte_count: usize,
    byte_hint: usize,
}

impl<'de> SeqAccess<'de> for HostileValues {
    type Error = HintError;

    fn next_element_seed<T: DeserializeSeed<'de>>(&mut self, seed: T) -> Result<Option<T::Value>, Self::Error> {
        if self.remaining == 0 {
            return Ok(None);
        }
        self.remaining -= 1;
        seed.deserialize(HostileFieldValue {
            stage: 0,
            byte_count: self.byte_count,
            byte_hint: self.byte_hint,
        })
        .map(Some)
    }

    fn size_hint(&self) -> Option<usize> {
        Some(self.reported)
    }
}

impl<'de> Deserializer<'de> for HostileValues {
    type Error = HintError;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_seq(self)
    }

    forward_to_deserialize_any! {
        bool i8 i16 i32 i64 u8 u16 u32 u64 f32 f64 char str string bytes byte_buf
        option unit unit_struct newtype_struct seq tuple tuple_struct map struct enum identifier
        ignored_any
    }
}

fn measure_bytes<T>(name: &str, f: impl FnOnce() -> T) -> (T, u64) {
    let session = Session::new().no_stdout().no_file();
    let operation = session.operation(name);
    let value = {
        let _span = operation.measure_thread().iterations(1);
        std::hint::black_box(f())
    };
    let allocated = session
        .to_report()
        .operations()
        .find_map(|(op_name, op)| (op_name == name).then(|| op.total_bytes_allocated()))
        .expect("registered operation is always present in the session report");
    (value, allocated)
}

#[test]
fn hostile_user_agent_serde_size_hints_stay_tightly_bounded() {
    let fv_size = size_of::<FieldValue>() as u64;

    // 1-byte UserAgentOwned with usize::MAX hints must clamp lines to 128 and bytes to 1,024.
    let (user_agent, allocated) = measure_bytes("ua_max", || {
        UserAgentOwned::deserialize(HostileValues {
            remaining: 1,
            reported: usize::MAX,
            byte_count: 1,
            byte_hint: usize::MAX,
        })
        .unwrap()
    });
    assert_eq!(user_agent.into_field_value().as_bytes(), b"a");
    let ceiling = 128 * fv_size + 2_048;
    assert!(
        allocated <= ceiling,
        "UserAgentOwned usize::MAX hint allocated {allocated} bytes (ceiling {ceiling})"
    );
}
