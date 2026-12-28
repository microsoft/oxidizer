// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Runtime and raw-source coverage for the independently selectable entity-tag family.

use http_headers::headers::ETag;
use http_headers::sink::{EncodedValues, FieldSink};
use http_headers::source::{FieldLines, FieldSource};
use http_headers::{DecodeErrorKind, DecodeMode, Field, FieldName, FieldValue, FieldValueRef};

http_headers_simd_testing::define_test_map!();

#[expect(clippy::unwrap_used, reason = "test failures provide sufficient context")]
fn round_trip_field<H: Field>(wire: &str)
where
    H::Owned: Clone + PartialEq + std::fmt::Debug,
{
    let mut source = TestMap::default();
    source
        .set_values(H::name(), EncodedValues::single(FieldValue::from_str(wire).unwrap()))
        .unwrap();
    assert!(H::view(&source).unwrap().is_some());
    let owned = H::owned(&source).unwrap().unwrap();
    let mut sink = TestMap::default();
    H::insert(&mut sink, owned.clone()).unwrap();
    assert!(H::view(&sink).unwrap().is_some());
    assert_eq!(H::owned(&sink).unwrap().unwrap(), owned);
    assert_eq!(
        sink.0.get(H::name()).unwrap().iter().map(FieldValue::as_bytes).collect::<Vec<_>>(),
        [wire.as_bytes()]
    );
    H::remove(&mut sink);
    assert!(H::view(&sink).unwrap().is_none());
}

#[derive(Clone, Copy, Debug)]
enum RawRepr {
    Single,
    Borrowed,
}

struct RawSource {
    bytes: &'static [u8],
    borrowed: [FieldValueRef<'static>; 1],
    repr: RawRepr,
}

impl RawSource {
    fn new(bytes: &'static [u8], repr: RawRepr) -> Self {
        Self {
            bytes,
            borrowed: [FieldValueRef::new(bytes)],
            repr,
        }
    }
}

impl FieldSource for RawSource {
    fn lines(&self, name: &'static FieldName) -> Option<FieldLines<'_>> {
        if name != &FieldName::Etag {
            return None;
        }
        match self.repr {
            RawRepr::Single => Some(FieldLines::single(name, self.bytes)),
            RawRepr::Borrowed => FieldLines::from_borrowed(name, &self.borrowed),
        }
    }
}

#[test]
fn etag_family_round_trips_at_runtime() {
    round_trip_field::<ETag>("\"etag-only\"");
}

#[test]
fn entity_tags_reject_del_from_raw_sources() {
    for bytes in [b"\"\x7f\"".as_slice(), b"\"abc\x7fdefgh\""] {
        let escaped = bytes.escape_ascii().to_string();
        for repr in [RawRepr::Single, RawRepr::Borrowed] {
            let source = RawSource::new(bytes, repr);
            for mode in [DecodeMode::Strict, DecodeMode::Relaxed] {
                let context = format!("ETag ({escaped:?}, {repr:?}, {mode:?})");
                assert_eq!(
                    ETag::view_with(&source, mode).expect_err(&context).kind(),
                    DecodeErrorKind::InvalidSyntax,
                    "{context}"
                );
                assert_eq!(
                    ETag::owned_with(&source, mode).expect_err(&context).kind(),
                    DecodeErrorKind::InvalidSyntax,
                    "{context}"
                );
            }
        }
    }
}
