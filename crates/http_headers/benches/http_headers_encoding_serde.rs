// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Encoding, `FieldSinkExt`, decode-and-forward view insertion, and Serde serialization/deserialization benchmarks.
//!
//! # Measurement boundaries
//!
//! - Every encoding benchmark reserves capacity in its destination [`HeaderMap`] in setup (`reserved_map`) so map growth stays outside measurement.
//! - Builder cases (`cache_control_builder_*`, `append_encoded_cache_control`) construct and encode the header value inside the measured body.
//! - Owned-insertion cases (`*_insert_owned`) build the typed owned header in setup and measure only inserting the prebuilt value.
//! - View cases (`*_view_decode_and_forward`) measure a full decode-and-forward path: looking up, decoding, and validating the source header via `view()` before forwarding it with `View::insert_into`.
//! - Serde serialization cases return the produced JSON `String` alongside the input value so output buffer teardown stays outside measurement, matching the deserialization cases.

#![expect(clippy::unwrap_used, reason = "benchmark fixtures and validated conversions must succeed")]

use std::hint::black_box;
use std::time::Duration;

use criterion::{BatchSize, Criterion};
use http::{HeaderMap, HeaderValue};
use http_headers::headers::{
    AcceptRanges, AcceptRangesOwned, CacheControl, CacheControlOwned, ContentLengthOwned, ContentType, ContentTypeOwned, ETag, ETagOwned,
    Host, HostOwned, StrictTransportSecurity,
};
use http_headers::sink::{EncodedValues, FieldSink, FieldSinkExt};
use http_headers::{FieldName, FieldValue};

const ENCODING_GROUP: &str = "http_headers_encoding_serde/encoding";
const SERDE_GROUP: &str = "http_headers_encoding_serde/serde";

fn reserved_map() -> HeaderMap {
    HeaderMap::with_capacity(4)
}

fn cache_control_owned() -> (HeaderMap, CacheControlOwned) {
    let header = CacheControlOwned::builder()
        .public()
        .max_age(Duration::from_secs(3_601))
        .immutable()
        .build()
        .unwrap();
    (reserved_map(), header)
}

fn accept_ranges_owned() -> (HeaderMap, AcceptRangesOwned) {
    (reserved_map(), AcceptRangesOwned::bytes())
}

fn content_type_source_and_sink() -> (HeaderMap, HeaderMap) {
    let mut source = HeaderMap::with_capacity(1);
    source.insert("content-type", HeaderValue::from_bytes(b"application/json; charset=utf-8").unwrap());
    (source, reserved_map())
}

fn etag_source_and_sink() -> (HeaderMap, HeaderMap) {
    let mut source = HeaderMap::with_capacity(1);
    source.insert("etag", HeaderValue::from_bytes(b"\"abc123def456\"").unwrap());
    (source, reserved_map())
}

fn hsts_source_and_sink() -> (HeaderMap, HeaderMap) {
    let mut source = HeaderMap::with_capacity(1);
    source.insert(
        "strict-transport-security",
        HeaderValue::from_bytes(b"max-age=31536000; includeSubDomains; preload").unwrap(),
    );
    (source, reserved_map())
}

fn host_owned_and_sink() -> (HeaderMap, HostOwned) {
    (reserved_map(), HostOwned::try_from("api.example.com:8443").unwrap())
}

fn serde_known_name() -> FieldName {
    FieldName::ContentType
}

fn serde_custom_name() -> FieldName {
    FieldName::try_from_bytes(b"x-correlation-id").unwrap()
}

fn serde_field_value() -> FieldValue {
    FieldValue::from_bytes(b"application/json; charset=utf-8").unwrap()
}

fn serde_encoded_values() -> EncodedValues {
    EncodedValues::from_vec(vec![
        FieldValue::from_bytes(b"max-age=3600").unwrap(),
        FieldValue::from_bytes(b"public").unwrap(),
    ])
}

fn serde_content_type() -> ContentTypeOwned {
    ContentTypeOwned::try_from("application/json; charset=utf-8").unwrap()
}

fn serde_cache_control() -> CacheControlOwned {
    CacheControlOwned::try_from("public, max-age=3600, immutable").unwrap()
}

fn serde_content_type_json() -> String {
    serde_json::to_string(&serde_content_type()).unwrap()
}

fn serde_known_name_json() -> String {
    serde_json::to_string(&serde_known_name()).unwrap()
}

fn serde_custom_name_json() -> String {
    serde_json::to_string(&serde_custom_name()).unwrap()
}

fn serde_etag() -> ETagOwned {
    ETagOwned::strong("rev-2025-01").unwrap()
}

fn serde_content_length() -> ContentLengthOwned {
    ContentLengthOwned::new(1_048_576)
}

#[metabench::benchmark(
    CACHE_CONTROL_BUILDER_PUBLIC,
    ENCODING_GROUP,
    "cache_control_builder_public",
    gungraun_setup = reserved_map
)]
fn cache_control_builder_public(mut sink: HeaderMap) -> (usize, HeaderMap) {
    sink.set_cache_control(CacheControl::public().max_age(Duration::from_secs(3_601)).immutable())
        .unwrap();
    (black_box(sink.len()), sink)
}

#[metabench::benchmark(
    CACHE_CONTROL_BUILDER_NO_CACHE,
    ENCODING_GROUP,
    "cache_control_builder_no_cache",
    gungraun_setup = reserved_map
)]
fn cache_control_builder_no_cache(mut sink: HeaderMap) -> (usize, HeaderMap) {
    sink.set_cache_control(CacheControl::no_cache().no_store()).unwrap();
    (black_box(sink.len()), sink)
}

#[metabench::benchmark(
    CACHE_CONTROL_INSERT_OWNED,
    ENCODING_GROUP,
    "cache_control_insert_owned",
    gungraun_setup = cache_control_owned
)]
fn cache_control_insert_owned(state: (HeaderMap, CacheControlOwned)) -> (usize, HeaderMap) {
    let (mut sink, header) = state;
    CacheControl::insert(&mut sink, black_box(header)).unwrap();
    (black_box(sink.len()), sink)
}

#[metabench::benchmark(
    ACCEPT_RANGES_INSERT_OWNED,
    ENCODING_GROUP,
    "accept_ranges_insert_owned",
    gungraun_setup = accept_ranges_owned
)]
fn accept_ranges_insert_owned(state: (HeaderMap, AcceptRangesOwned)) -> (usize, HeaderMap) {
    let (mut sink, header) = state;
    AcceptRanges::insert(&mut sink, black_box(header)).unwrap();
    (black_box(sink.len()), sink)
}

#[metabench::benchmark(
    HOST_INSERT_OWNED,
    ENCODING_GROUP,
    "host_insert_owned",
    gungraun_setup = host_owned_and_sink
)]
fn host_insert_owned(state: (HeaderMap, HostOwned)) -> (usize, HeaderMap) {
    let (mut sink, header) = state;
    Host::insert(&mut sink, black_box(header)).unwrap();
    (black_box(sink.len()), sink)
}

#[metabench::benchmark(
    APPEND_ENCODED_CACHE_CONTROL,
    ENCODING_GROUP,
    "append_encoded_cache_control",
    gungraun_setup = reserved_map
)]
fn append_encoded_cache_control(mut sink: HeaderMap) -> (usize, HeaderMap) {
    sink.append_encoded(CacheControl::name(), CacheControl::private().max_age(Duration::from_secs(61)))
        .unwrap();
    (black_box(sink.len()), sink)
}

#[metabench::benchmark(
    CONTENT_TYPE_VIEW_DECODE_AND_FORWARD,
    ENCODING_GROUP,
    "content_type_view_decode_and_forward",
    gungraun_setup = content_type_source_and_sink
)]
fn content_type_view_decode_and_forward(state: (HeaderMap, HeaderMap)) -> (usize, HeaderMap, HeaderMap) {
    let (source, mut sink) = state;
    let view = ContentType::view(black_box(&source)).unwrap().unwrap();
    view.insert_into(&mut sink).unwrap();
    (black_box(sink.len()), source, sink)
}

#[metabench::benchmark(
    ETAG_VIEW_DECODE_AND_FORWARD,
    ENCODING_GROUP,
    "etag_view_decode_and_forward",
    gungraun_setup = etag_source_and_sink
)]
fn etag_view_decode_and_forward(state: (HeaderMap, HeaderMap)) -> (usize, HeaderMap, HeaderMap) {
    let (source, mut sink) = state;
    let view = ETag::view(black_box(&source)).unwrap().unwrap();
    view.insert_into(&mut sink).unwrap();
    (black_box(sink.len()), source, sink)
}

#[metabench::benchmark(
    HSTS_VIEW_DECODE_AND_FORWARD,
    ENCODING_GROUP,
    "hsts_view_decode_and_forward",
    gungraun_setup = hsts_source_and_sink
)]
fn hsts_view_decode_and_forward(state: (HeaderMap, HeaderMap)) -> (usize, HeaderMap, HeaderMap) {
    let (source, mut sink) = state;
    let view = StrictTransportSecurity::view(black_box(&source)).unwrap().unwrap();
    view.insert_into(&mut sink).unwrap();
    (black_box(sink.len()), source, sink)
}

#[metabench::benchmark(
    SERDE_SERIALIZE_KNOWN_NAME,
    SERDE_GROUP,
    "serialize_known_name",
    gungraun_setup = serde_known_name
)]
fn serde_serialize_known_name(value: FieldName) -> (String, FieldName) {
    let json = serde_json::to_string(black_box(&value)).unwrap();
    (black_box(json), value)
}

#[metabench::benchmark(
    SERDE_SERIALIZE_CUSTOM_NAME,
    SERDE_GROUP,
    "serialize_custom_name",
    gungraun_setup = serde_custom_name
)]
fn serde_serialize_custom_name(value: FieldName) -> (String, FieldName) {
    let json = serde_json::to_string(black_box(&value)).unwrap();
    (black_box(json), value)
}

#[metabench::benchmark(
    SERDE_DESERIALIZE_KNOWN_NAME,
    SERDE_GROUP,
    "deserialize_known_name",
    gungraun_setup = serde_known_name_json
)]
fn serde_deserialize_known_name(json: String) -> (FieldName, String) {
    let parsed: FieldName = serde_json::from_str(black_box(&json)).unwrap();
    (black_box(parsed), json)
}

#[metabench::benchmark(
    SERDE_DESERIALIZE_CUSTOM_NAME,
    SERDE_GROUP,
    "deserialize_custom_name",
    gungraun_setup = serde_custom_name_json
)]
fn serde_deserialize_custom_name(json: String) -> (FieldName, String) {
    let parsed: FieldName = serde_json::from_str(black_box(&json)).unwrap();
    (black_box(parsed), json)
}

#[metabench::benchmark(
    SERDE_SERIALIZE_FIELD_VALUE,
    SERDE_GROUP,
    "serialize_field_value",
    gungraun_setup = serde_field_value
)]
fn serde_serialize_field_value(value: FieldValue) -> (String, FieldValue) {
    let json = serde_json::to_string(black_box(&value)).unwrap();
    (black_box(json), value)
}

#[metabench::benchmark(
    SERDE_SERIALIZE_ENCODED_VALUES,
    SERDE_GROUP,
    "serialize_encoded_values",
    gungraun_setup = serde_encoded_values
)]
fn serde_serialize_encoded_values(value: EncodedValues) -> (String, EncodedValues) {
    let json = serde_json::to_string(black_box(&value)).unwrap();
    (black_box(json), value)
}

#[metabench::benchmark(
    SERDE_SERIALIZE_CONTENT_TYPE,
    SERDE_GROUP,
    "serialize_content_type",
    gungraun_setup = serde_content_type
)]
fn serde_serialize_content_type(value: ContentTypeOwned) -> (String, ContentTypeOwned) {
    let json = serde_json::to_string(black_box(&value)).unwrap();
    (black_box(json), value)
}

#[metabench::benchmark(
    SERDE_DESERIALIZE_CONTENT_TYPE,
    SERDE_GROUP,
    "deserialize_content_type",
    gungraun_setup = serde_content_type_json
)]
fn serde_deserialize_content_type(json: String) -> (ContentTypeOwned, String) {
    let parsed: ContentTypeOwned = serde_json::from_str(black_box(&json)).unwrap();
    (black_box(parsed), json)
}

#[metabench::benchmark(
    SERDE_SERIALIZE_CACHE_CONTROL,
    SERDE_GROUP,
    "serialize_cache_control",
    gungraun_setup = serde_cache_control
)]
fn serde_serialize_cache_control(value: CacheControlOwned) -> (String, CacheControlOwned) {
    let json = serde_json::to_string(black_box(&value)).unwrap();
    (black_box(json), value)
}

#[metabench::benchmark(
    SERDE_SERIALIZE_ETAG,
    SERDE_GROUP,
    "serialize_etag",
    gungraun_setup = serde_etag
)]
fn serde_serialize_etag(value: ETagOwned) -> (String, ETagOwned) {
    let json = serde_json::to_string(black_box(&value)).unwrap();
    (black_box(json), value)
}

#[metabench::benchmark(
    SERDE_SERIALIZE_CONTENT_LENGTH,
    SERDE_GROUP,
    "serialize_content_length",
    gungraun_setup = serde_content_length
)]
fn serde_serialize_content_length(value: ContentLengthOwned) -> (String, ContentLengthOwned) {
    let json = serde_json::to_string(black_box(&value)).unwrap();
    (black_box(json), value)
}

fn criterion_benchmarks(criterion: &mut Criterion) {
    let mut encoding = criterion.benchmark_group(ENCODING_GROUP);
    macro_rules! enc {
        ($id:ident, $setup:ident, $function:ident) => {
            encoding.bench_function($id.benchmark_name(), |bencher| {
                bencher.iter_batched($setup, $function, BatchSize::SmallInput);
            });
        };
    }
    enc!(CACHE_CONTROL_BUILDER_PUBLIC, reserved_map, cache_control_builder_public);
    enc!(CACHE_CONTROL_BUILDER_NO_CACHE, reserved_map, cache_control_builder_no_cache);
    enc!(CACHE_CONTROL_INSERT_OWNED, cache_control_owned, cache_control_insert_owned);
    enc!(ACCEPT_RANGES_INSERT_OWNED, accept_ranges_owned, accept_ranges_insert_owned);
    enc!(HOST_INSERT_OWNED, host_owned_and_sink, host_insert_owned);
    enc!(APPEND_ENCODED_CACHE_CONTROL, reserved_map, append_encoded_cache_control);
    enc!(
        CONTENT_TYPE_VIEW_DECODE_AND_FORWARD,
        content_type_source_and_sink,
        content_type_view_decode_and_forward
    );
    enc!(ETAG_VIEW_DECODE_AND_FORWARD, etag_source_and_sink, etag_view_decode_and_forward);
    enc!(HSTS_VIEW_DECODE_AND_FORWARD, hsts_source_and_sink, hsts_view_decode_and_forward);
    encoding.finish();

    let mut serde = criterion.benchmark_group(SERDE_GROUP);
    macro_rules! ser {
        ($id:ident, $setup:ident, $function:ident) => {
            serde.bench_function($id.benchmark_name(), |bencher| {
                bencher.iter_batched($setup, $function, BatchSize::SmallInput);
            });
        };
    }
    ser!(SERDE_SERIALIZE_KNOWN_NAME, serde_known_name, serde_serialize_known_name);
    ser!(SERDE_SERIALIZE_CUSTOM_NAME, serde_custom_name, serde_serialize_custom_name);
    ser!(SERDE_DESERIALIZE_KNOWN_NAME, serde_known_name_json, serde_deserialize_known_name);
    ser!(SERDE_DESERIALIZE_CUSTOM_NAME, serde_custom_name_json, serde_deserialize_custom_name);
    ser!(SERDE_SERIALIZE_FIELD_VALUE, serde_field_value, serde_serialize_field_value);
    ser!(SERDE_SERIALIZE_ENCODED_VALUES, serde_encoded_values, serde_serialize_encoded_values);
    ser!(SERDE_SERIALIZE_CONTENT_TYPE, serde_content_type, serde_serialize_content_type);
    ser!(
        SERDE_DESERIALIZE_CONTENT_TYPE,
        serde_content_type_json,
        serde_deserialize_content_type
    );
    ser!(SERDE_SERIALIZE_CACHE_CONTROL, serde_cache_control, serde_serialize_cache_control);
    ser!(SERDE_SERIALIZE_ETAG, serde_etag, serde_serialize_etag);
    ser!(SERDE_SERIALIZE_CONTENT_LENGTH, serde_content_length, serde_serialize_content_length);
    serde.finish();
}

metabench::main!(
    criterion = criterion_benchmarks,
    benchmarks = [
        CACHE_CONTROL_BUILDER_PUBLIC,
        CACHE_CONTROL_BUILDER_NO_CACHE,
        CACHE_CONTROL_INSERT_OWNED,
        ACCEPT_RANGES_INSERT_OWNED,
        HOST_INSERT_OWNED,
        APPEND_ENCODED_CACHE_CONTROL,
        CONTENT_TYPE_VIEW_DECODE_AND_FORWARD,
        ETAG_VIEW_DECODE_AND_FORWARD,
        HSTS_VIEW_DECODE_AND_FORWARD,
        SERDE_SERIALIZE_KNOWN_NAME,
        SERDE_SERIALIZE_CUSTOM_NAME,
        SERDE_DESERIALIZE_KNOWN_NAME,
        SERDE_DESERIALIZE_CUSTOM_NAME,
        SERDE_SERIALIZE_FIELD_VALUE,
        SERDE_SERIALIZE_ENCODED_VALUES,
        SERDE_SERIALIZE_CONTENT_TYPE,
        SERDE_DESERIALIZE_CONTENT_TYPE,
        SERDE_SERIALIZE_CACHE_CONTROL,
        SERDE_SERIALIZE_ETAG,
        SERDE_SERIALIZE_CONTENT_LENGTH,
    ],
);
