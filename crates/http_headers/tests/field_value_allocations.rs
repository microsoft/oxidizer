// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Allocation-free round trips through retained HTTP header storage.

#![cfg(all(feature = "http", not(miri)))]

use alloc_tracker::{Allocator, Session};
use http::HeaderValue;
use http_headers::FieldValue;

#[global_allocator]
static ALLOCATOR: Allocator<std::alloc::System> = Allocator::system();

#[test]
fn retained_http_values_return_their_owner_without_allocating_a_wrapper() {
    for sensitive in [false, true] {
        let mut original = HeaderValue::from_bytes(&[b'x'; 128]).unwrap();
        original.set_sensitive(sensitive);
        let pointer = original.as_bytes().as_ptr();
        for value in [FieldValue::from(&original), FieldValue::from(original)] {
            let session = Session::new().no_stdout().no_file();
            let operation = session.operation("http_round_trip");
            let converted;
            {
                let _span = operation.measure_thread().iterations(1);
                converted = HeaderValue::try_from(std::hint::black_box(value)).unwrap();
                std::hint::black_box(&converted);
            }
            assert_eq!(converted.as_bytes(), [b'x'; 128]);
            assert_eq!(converted.as_bytes().as_ptr(), pointer);
            assert_eq!(converted.is_sensitive(), sensitive);
            let allocated = session
                .to_report()
                .operations()
                .find_map(|(name, operation)| (name == "http_round_trip").then(|| operation.total_bytes_allocated()))
                .unwrap();
            assert_eq!(allocated, 0);
        }
    }
}

#[cfg(all(feature = "serde", feature = "headers-user-agent"))]
mod serde_size_hint_bounds {
    use std::fmt;

    use alloc_tracker::Session;
    use http_headers::FieldValue;
    use http_headers::headers::UserAgentOwned;
    use http_headers::sink::EncodedValues;
    use serde::de::{Deserialize, DeserializeSeed, Deserializer, SeqAccess, Visitor};
    use serde::forward_to_deserialize_any;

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
    fn hostile_and_small_serde_size_hints_stay_tightly_bounded() {
        let fv_size = size_of::<FieldValue>() as u64;

        // 1-byte FieldValue with usize::MAX byte hint must stay bounded near 1,024 bytes.
        let (fv, fv_max_bytes) = measure_bytes("fv_max", || {
            FieldValue::deserialize(HostileFieldValue {
                stage: 0,
                byte_count: 1,
                byte_hint: usize::MAX,
            })
            .unwrap()
        });
        assert_eq!(fv.as_bytes(), b"a");
        assert!(fv_max_bytes <= 2_048, "FieldValue usize::MAX hint allocated {fv_max_bytes} bytes");

        // 1-byte FieldValue with small hint (1) must not reserve SIZE_HINT_RESERVE_LIMIT.
        let (fv_small, fv_small_bytes) = measure_bytes("fv_small", || {
            FieldValue::deserialize(HostileFieldValue {
                stage: 0,
                byte_count: 1,
                byte_hint: 1,
            })
            .unwrap()
        });
        assert_eq!(fv_small.as_bytes(), b"a");
        assert!(fv_small_bytes < 512, "FieldValue hint=1 allocated {fv_small_bytes} bytes");

        // 1-byte UserAgentOwned with usize::MAX hints must clamp lines to 128 and bytes to 1,024.
        let (ua, ua_max_bytes) = measure_bytes("ua_max", || {
            UserAgentOwned::deserialize(HostileValues {
                remaining: 1,
                reported: usize::MAX,
                byte_count: 1,
                byte_hint: usize::MAX,
            })
            .unwrap()
        });
        assert_eq!(ua.into_field_value().as_bytes(), b"a");
        let ua_ceiling = 128 * fv_size + 2_048;
        assert!(
            ua_max_bytes <= ua_ceiling,
            "UserAgentOwned usize::MAX hint allocated {ua_max_bytes} bytes (ceiling {ua_ceiling})"
        );

        // 1-element EncodedValues with hint=1 must not reserve SIZE_HINT_RESERVE_LIMIT slots (~24-72 KiB).
        let (ev_small, ev_small_bytes) = measure_bytes("ev_small", || {
            EncodedValues::deserialize(HostileValues {
                remaining: 1,
                reported: 1,
                byte_count: 1,
                byte_hint: 1,
            })
            .unwrap()
        });
        assert_eq!(ev_small.iter().next().unwrap().as_bytes(), b"a");
        let small_ceiling = 4 * fv_size + 512;
        assert!(
            ev_small_bytes <= small_ceiling,
            "EncodedValues hint=1 allocated {ev_small_bytes} bytes (ceiling {small_ceiling})"
        );

        // 1-element EncodedValues with usize::MAX hints stays bounded by 1,024 slots + 1,024 bytes.
        let (ev_max, ev_max_bytes) = measure_bytes("ev_max", || {
            EncodedValues::deserialize(HostileValues {
                remaining: 1,
                reported: usize::MAX,
                byte_count: 1,
                byte_hint: usize::MAX,
            })
            .unwrap()
        });
        assert_eq!(ev_max.iter().next().unwrap().as_bytes(), b"a");
        let ev_ceiling = 1_024 * fv_size + 4_096;
        assert!(
            ev_max_bytes <= ev_ceiling,
            "EncodedValues usize::MAX hint allocated {ev_max_bytes} bytes (ceiling {ev_ceiling})"
        );
    }
}
