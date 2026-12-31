// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Serde preserves range header identity and canonical wire data.

#![expect(clippy::unwrap_used, reason = "test fixture and round-trip failures provide sufficient context")]

use http_headers::headers::{ByteRangeSpec, CompleteLength, ContentRangeOwned, RangeOwned};

fn assert_range_round_trip(value: &RangeOwned) {
    let json = serde_json::to_string(value).unwrap();
    let decoded: RangeOwned = serde_json::from_str(&json).unwrap();
    assert_eq!(&decoded, value);
    assert_eq!(decoded.is_bytes(), value.is_bytes());
    assert_eq!(decoded.as_field_value().as_bytes(), value.as_field_value().as_bytes());
}

fn assert_content_range_round_trip(value: &ContentRangeOwned) {
    let json = serde_json::to_string(value).unwrap();
    let decoded: ContentRangeOwned = serde_json::from_str(&json).unwrap();
    assert_eq!(&decoded, value);
    assert_eq!(decoded.byte_range(), value.byte_range());
    assert_eq!(decoded.as_field_value().as_bytes(), value.as_field_value().as_bytes());
}

#[test]
fn reserved_unit_case_variants_round_trip_through_serde() {
    for mask in 0..32 {
        let unit: String = b"bytes"
            .iter()
            .enumerate()
            .map(|(index, byte)| {
                char::from(if mask & (1 << index) == 0 {
                    *byte
                } else {
                    byte.to_ascii_uppercase()
                })
            })
            .collect();
        assert_range_round_trip(&RangeOwned::try_from(format!("{unit}=0-1").as_str()).unwrap());
        assert_content_range_round_trip(&ContentRangeOwned::try_from(format!("{unit} 0-1/2").as_str()).unwrap());
    }
}

#[test]
fn byte_specific_constructors_round_trip_through_serde() {
    let range = RangeOwned::bytes([
        ByteRangeSpec::from_to(0, 1).unwrap(),
        ByteRangeSpec::starting_at(3),
        ByteRangeSpec::suffix(2),
    ])
    .unwrap();
    assert_range_round_trip(&range);

    for content in [
        ContentRangeOwned::bytes(0, 1, CompleteLength::Known(2)).unwrap(),
        ContentRangeOwned::bytes_range(0..2, CompleteLength::Unknown).unwrap(),
        ContentRangeOwned::unsatisfied_bytes(2).unwrap(),
    ] {
        assert_content_range_round_trip(&content);
    }
}

#[test]
fn extension_units_round_trip_through_serde() {
    for unit in ["items", "Items", "bytesx", "xbytes", "ByTeS-x"] {
        assert_range_round_trip(&RangeOwned::extension(unit, "opaque").unwrap());
        assert_content_range_round_trip(&ContentRangeOwned::extension(unit, "\topaque / payload\t").unwrap());
    }
}

#[test]
fn canonical_accept_ranges_round_trip_through_serde() {
    use http_headers::headers::AcceptRangesOwned;

    for canonical in [AcceptRangesOwned::bytes(), AcceptRangesOwned::none()] {
        let encoded = serde_json::to_value(&canonical).unwrap();
        let restored: AcceptRangesOwned = serde_json::from_value(encoded).unwrap();
        assert_eq!(restored.is_none(), canonical.is_none());
        assert_eq!(restored.to_string(), canonical.to_string());
        assert_eq!(restored.units().collect::<Vec<_>>(), canonical.units().collect::<Vec<_>>());
    }
}
