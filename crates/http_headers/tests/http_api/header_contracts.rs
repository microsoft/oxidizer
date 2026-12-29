// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Header storage contracts through the HTTP adapter.

use std::hash::{Hash, Hasher};

use http_headers::headers::{AcceptEncoding, AcceptEncodingOwned, Allow, MethodView};
use http_headers::sink::{EncodedValues, FieldEncodeOutput, FieldEncoder, FieldSink, FieldValueWriter, InsertError, InsertErrorKind};
use http_headers::{DecodeErrorKind, FieldName, FieldSensitivity, FieldValue};

#[derive(Default, Debug, Eq, PartialEq)]
struct HashWrites(Vec<u8>);

impl Hasher for HashWrites {
    fn write(&mut self, bytes: &[u8]) {
        self.0.extend_from_slice(bytes);
    }

    fn finish(&self) -> u64 {
        0
    }
}

fn hash_writes(value: impl Hash) -> HashWrites {
    let mut writes = HashWrites::default();
    value.hash(&mut writes);
    writes
}

struct WrongLength {
    announced: usize,
    bytes: Vec<u8>,
}

impl FieldEncoder for WrongLength {
    fn encode<O: FieldEncodeOutput>(self, output: &mut O) -> Result<(), InsertError> {
        let mut writer = output.begin_value(self.announced, FieldSensitivity::Sensitive)?;
        writer.write_bytes(&self.bytes)?;
        writer.finish()
    }
}

#[test]
fn http_adapter_sensitive_storage_and_announced_lengths() {
    for length in [1, 63, 64, 65, 128] {
        let mut value = http::HeaderValue::from_bytes(&vec![b'a'; length]).unwrap();
        value.set_sensitive(true);
        let owned = FieldValue::from(value.clone());
        assert!(owned.is_sensitive());
        assert_eq!(owned.as_bytes(), value.as_bytes());
        let restored = http::HeaderValue::try_from(owned).unwrap();
        assert_eq!(restored.as_bytes(), value.as_bytes());
        assert!(restored.is_sensitive());
        let mut map = http::HeaderMap::new();
        map.set_encoded(
            &FieldName::UserAgent,
            WrongLength {
                announced: length,
                bytes: vec![b'a'; length],
            },
        )
        .unwrap();
        assert_eq!(map.get("user-agent").unwrap().as_bytes(), vec![b'a'; length]);
        assert!(map.get("user-agent").unwrap().is_sensitive());
    }
    let mut map = http::HeaderMap::new();
    map.set_values(
        &FieldName::Vary,
        ["Origin", "Accept"].into_iter().map(FieldValue::from_static).collect(),
    )
    .unwrap();
    assert_eq!(
        map.get_all("vary").iter().map(http::HeaderValue::as_bytes).collect::<Vec<_>>(),
        [b"Origin".as_slice(), b"Accept"]
    );
    assert_eq!(
        map.set_encoded(
            &FieldName::Vary,
            WrongLength {
                announced: 1,
                bytes: b"too long".to_vec()
            }
        )
        .unwrap_err()
        .kind(),
        InsertErrorKind::InvalidEncoding
    );
    assert_eq!(map.get_all("vary").iter().count(), 2);
}

#[test]
fn trusted_http_lists_report_error_indices_and_hash_each_line() {
    let mut malformed_weight = http::HeaderMap::new();
    malformed_weight.insert("accept-encoding", http::HeaderValue::from_static("gzip,identity;q="));
    assert_eq!(
        AcceptEncoding::view(&malformed_weight).unwrap_err().kind(),
        DecodeErrorKind::InvalidSyntax
    );
    let mut map = http::HeaderMap::new();
    map.append("allow", http::HeaderValue::from_static("GET"));
    map.append("allow", http::HeaderValue::from_static("POST, PUT"));
    let owned = Allow::owned(&map).unwrap().unwrap();
    assert_eq!(owned.values().len(), 2);
    assert_eq!(owned.methods().map(MethodView::as_str).collect::<Vec<_>>(), ["GET", "POST", "PUT"]);
    let mut manual = HashWrites::default();
    let stored: Vec<_> = owned.values().map(|value| value.try_to_field_value().unwrap()).collect();
    stored.as_slice().hash(&mut manual);
    assert_eq!(hash_writes(&owned), manual);
    for index in 0..3 {
        let mut map = http::HeaderMap::new();
        for line in 0..3 {
            map.append(
                "allow",
                http::HeaderValue::from_static(if line == index { "\"unfinished" } else { "GET" }),
            );
        }
        assert_eq!(Allow::view(&map).unwrap_err().value_index(), Some(index));
        assert_eq!(Allow::owned(&map).unwrap_err().value_index(), Some(index));
    }
    let mut map = http::HeaderMap::new();
    map.insert("allow", http::HeaderValue::from_static("bad method"));
    assert_eq!(Allow::owned(&map).unwrap_err().kind(), DecodeErrorKind::InvalidToken);
    let mut empty = http::HeaderMap::new();
    empty.append_values(&FieldName::Allow, EncodedValues::new()).unwrap();
    assert!(empty.is_empty());
    let mut recognized = http::HeaderMap::new();
    recognized.insert("allow", http::HeaderValue::from_static("GET, POST"));
    assert_eq!(
        Allow::owned(&recognized)
            .unwrap()
            .unwrap()
            .methods()
            .map(MethodView::as_str)
            .collect::<Vec<_>>(),
        ["GET", "POST"]
    );
}

#[test]
#[cfg_attr(
    miri,
    ignore = "parses a 65537-byte trusted Accept-Encoding value; weighted negotiation builders run under Miri on smaller inputs"
)]
fn trusted_oversized_weighted_member_cannot_reenter_a_bounded_builder() {
    let mut source = http::HeaderMap::new();
    source.insert("accept-encoding", http::HeaderValue::from_str(&"a".repeat(65537)).unwrap());
    let header = AcceptEncoding::view(&source).unwrap().unwrap();
    let entry = header.entries().next().unwrap();
    assert_eq!(
        AcceptEncodingOwned::from_entries([entry]).unwrap_err().kind(),
        DecodeErrorKind::SourceLimitExceeded
    );
}

struct BeginOnly;

impl FieldEncoder for BeginOnly {
    fn encode<O: FieldEncodeOutput>(self, output: &mut O) -> Result<(), InsertError> {
        let _writer = output.begin_value(isize::MAX as usize, FieldSensitivity::NonSensitive)?;
        Err(InsertError::new(InsertErrorKind::InvalidValue))
    }
}

#[test]
fn http_announced_maximum_is_checked_without_allocating() {
    let mut sink = http::HeaderMap::new();
    assert_eq!(
        sink.set_encoded(&FieldName::Allow, BeginOnly).unwrap_err().kind(),
        InsertErrorKind::InvalidValue
    );
    assert!(sink.is_empty());
}
