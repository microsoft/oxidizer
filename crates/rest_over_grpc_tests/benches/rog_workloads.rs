// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Isolated request overlays and streamed JSON/NDJSON/SSE framing.

#![allow(missing_docs, reason = "benchmark code has no public API")]
#![allow(clippy::unwrap_used, clippy::panic, reason = "invalid benchmark fixtures must fail the run")]
#![allow(clippy::needless_pass_by_value, reason = "Gungraun owns prepared inputs")]
#![expect(
    clippy::exit,
    clippy::missing_docs_in_private_items,
    unused_qualifications,
    reason = "metabench emits Gungraun entry points"
)]

use std::borrow::Borrow;
use std::collections::BTreeMap;
use std::hint::black_box;
use std::sync::LazyLock;

use criterion::{BatchSize, BenchmarkId, Criterion, Throughput};
use futures::StreamExt as _;
use futures::executor::block_on;
use http::HeaderMap;
use rest_over_grpc::codegen_helpers::{RequestBodyKind, StreamEncoding, decode_request, encode_frames};
use rest_over_grpc::handling::{Context, Status};
use rest_over_grpc::transcoding::{Transcode, TranscodeResponse};
use rest_over_grpc_tests::custom::pb::SearchShelvesRequest;
use serde::Serialize;
use serde_json::Value;

const OVERLAY: &str = "rog_workloads/overlay";
const FRAMING: &str = "rog_workloads/framing";

static KEYS: LazyLock<Vec<(String, String)>> = LazyLock::new(|| (0..128).map(|i| (format!("k{i}"), format!("options.k{i}"))).collect());

struct TypedInput {
    shape: &'static str,
    query: Vec<(&'static str, &'static str)>,
    body: Vec<u8>,
}

fn typed_input(shape: &'static str, width: usize) -> TypedInput {
    let mut query = Vec::with_capacity(width);
    let mut fields = BTreeMap::new();
    for (key, dotted) in &KEYS[..width] {
        match shape {
            "flat" => query.push((key.as_str(), "42")),
            "escaped" => query.push((key.as_str(), "%34%32")),
            "boolean" => query.push((key.as_str(), "true")),
            "dotted" => query.push((dotted.as_str(), "42")),
            "overlap" | "nested" => {
                fields.insert(key, 0);
                query.push((if shape == "nested" { dotted } else { key }.as_str(), "42"));
            }
            "list" => query.extend([(key.as_str(), "42"), (key.as_str(), "43")]),
            _ => panic!("unknown typed fixture"),
        }
    }
    let body = match shape {
        "overlap" => serde_json::to_vec(&fields).unwrap(),
        "nested" => serde_json::to_vec(&serde_json::json!({"options": fields})).unwrap(),
        _ => Vec::new(),
    };
    TypedInput { shape, query, body }
}

fn typed<T: serde::de::DeserializeOwned>(input: &TypedInput) -> T {
    decode_request(black_box(&input.query), black_box(&input.body), RequestBodyKind::Whole).unwrap()
}

enum WidthResult {
    Boolean(BTreeMap<String, bool>),
    List(BTreeMap<String, Vec<u32>>),
    Nested(BTreeMap<String, BTreeMap<String, u32>>),
    Flat(BTreeMap<String, u32>),
}

fn verified_typed(input: TypedInput) -> impl Borrow<TypedInput> {
    let expected = input.query.len();
    let (result, input) = decode_width(Box::new(input));
    match result {
        WidthResult::Boolean(map) => {
            assert_eq!(map.len(), expected);
            assert!(map.values().all(|v| *v));
        }
        WidthResult::List(map) => {
            assert_eq!(map.len() * 2, expected);
            assert!(map.values().all(|v| v == &[42, 43]));
        }
        WidthResult::Nested(map) => verify_numbers(&map["options"], expected),
        WidthResult::Flat(map) => verify_numbers(&map, expected),
    }
    input
}

fn verify_numbers(map: &BTreeMap<String, u32>, expected: usize) {
    assert_eq!(map.len(), expected);
    for (key, _) in &KEYS[..expected] {
        assert_eq!(map[key], 42);
    }
}

#[metabench::benchmark(WIDTH, OVERLAY, "width", gungraun_setup = verified_typed)]
#[bench::flat_1(typed_input("flat", 1))]
#[bench::flat_8(typed_input("flat", 8))]
#[bench::flat_9(typed_input("flat", 9))]
#[bench::flat_64(typed_input("flat", 64))]
#[bench::flat_128(typed_input("flat", 128))]
#[bench::boolean_1(typed_input("boolean", 1))]
#[bench::boolean_8(typed_input("boolean", 8))]
#[bench::boolean_9(typed_input("boolean", 9))]
#[bench::boolean_64(typed_input("boolean", 64))]
#[bench::boolean_128(typed_input("boolean", 128))]
#[bench::dotted_1(typed_input("dotted", 1))]
#[bench::dotted_8(typed_input("dotted", 8))]
#[bench::dotted_9(typed_input("dotted", 9))]
#[bench::dotted_64(typed_input("dotted", 64))]
#[bench::dotted_128(typed_input("dotted", 128))]
#[bench::nested_1(typed_input("nested", 1))]
#[bench::nested_8(typed_input("nested", 8))]
#[bench::nested_9(typed_input("nested", 9))]
#[bench::nested_64(typed_input("nested", 64))]
#[bench::nested_128(typed_input("nested", 128))]
#[bench::overlap_1(typed_input("overlap", 1))]
#[bench::overlap_8(typed_input("overlap", 8))]
#[bench::overlap_9(typed_input("overlap", 9))]
#[bench::overlap_64(typed_input("overlap", 64))]
#[bench::overlap_128(typed_input("overlap", 128))]
#[bench::escaped_8(typed_input("escaped", 8))]
#[bench::list_8(typed_input("list", 8))]
fn decode_width<S: Borrow<TypedInput>>(owner: S) -> (WidthResult, S) {
    let input = owner.borrow();
    let result = match input.shape {
        "boolean" => WidthResult::Boolean(typed(input)),
        "list" => WidthResult::List(typed(input)),
        "dotted" | "nested" => WidthResult::Nested(typed(input)),
        _ => WidthResult::Flat(typed(input)),
    };
    (black_box(result), owner)
}

#[allow(
    clippy::all,
    clippy::pedantic,
    clippy::nursery,
    clippy::restriction,
    unreachable_pub,
    reason = "generated width fixture"
)]
mod library {
    include!(concat!(env!("OUT_DIR"), "/width/library.rs"));
    include!(concat!(env!("OUT_DIR"), "/width/library.serde.rs"));
    include!(concat!(env!("OUT_DIR"), "/width/library.rest.rs"));
}

#[allow(
    clippy::all,
    clippy::pedantic,
    clippy::nursery,
    clippy::restriction,
    unreachable_pub,
    reason = "generated width dispatcher"
)]
mod transcoder {
    use super::library;
    include!(concat!(env!("OUT_DIR"), "/width/transcoder.rest.rs"));
}

struct Echo;

impl library::Echo for Echo {
    async fn read(&self, request: library::Input, _: &mut Context) -> Result<library::Input, Status> {
        Ok(request)
    }
}

fn generated_input(width: usize) -> String {
    let query = (0..width).map(|i| format!("options.field_{i}=42")).collect::<Vec<_>>().join("&");
    format!("/read?{query}")
}

fn verified_generated(path: String) -> String {
    let (TranscodeResponse::Unary(response), path) = generated_width(path) else {
        panic!("expected a unary response");
    };
    assert_eq!(response.status(), http::StatusCode::OK);
    let body: Value = serde_json::from_slice(response.body()).unwrap();
    let width = path.split('&').count();
    assert_eq!(body["options"].as_object().unwrap().len(), width);
    for i in 0..width {
        assert_eq!(body["options"][format!("k{i}")], 42);
    }
    path
}

#[metabench::benchmark(GENERATED_WIDTH, OVERLAY, "generated_width", gungraun_setup = verified_generated)]
#[bench::fields_1(generated_input(1))]
#[bench::fields_8(generated_input(8))]
#[bench::fields_9(generated_input(9))]
#[bench::fields_64(generated_input(64))]
#[bench::fields_128(generated_input(128))]
fn generated_width<S: AsRef<str>>(path: S) -> (TranscodeResponse, S) {
    let response = block_on(transcoder::Transcoder::new(Echo).transcode("GET", black_box(path.as_ref()), HeaderMap::new(), b""));
    (black_box(response), path)
}

struct OverlayInput {
    body: &'static [u8],
    query: Vec<(&'static str, &'static str)>,
}

fn overlay_input(case: &str) -> OverlayInput {
    let (body, query) = match case {
        "body_only" => (br#"{"k0":"body","k1":"body"}"#.as_slice(), vec![]),
        "flat_small" => (br#"{"k0":"body","k1":"body"}"#.as_slice(), vec![("k0", "query")]),
        "flat_many" => (
            br#"{"k0":"body","k1":"body","k2":"body","k3":"body","k4":"body","k5":"body","k6":"body","k7":"body"}"#.as_slice(),
            vec![
                ("k0", "query"),
                ("k1", "query"),
                ("k2", "query"),
                ("k3", "query"),
                ("k4", "query"),
                ("k5", "query"),
                ("k6", "query"),
                ("k7", "query"),
            ],
        ),
        "dotted_small" => (br#"{"k0":"body"}"#.as_slice(), vec![("options.enabled", "true")]),
        "dotted_many" => (
            br#"{"k0":"body","k1":"body","k2":"body","k3":"body"}"#.as_slice(),
            vec![
                ("options.enabled", "true"),
                ("options.label", "science"),
                ("other.enabled", "false"),
                ("other.label", "history"),
            ],
        ),
        _ => panic!("unknown overlay fixture"),
    };
    OverlayInput { body, query }
}

#[metabench::benchmark(DECODE, OVERLAY, "decode", gungraun_setup = verified_overlay)]
#[bench::body_only(overlay_input("body_only"))]
#[bench::flat_small(overlay_input("flat_small"))]
#[bench::flat_many(overlay_input("flat_many"))]
#[bench::dotted_small(overlay_input("dotted_small"))]
#[bench::dotted_many(overlay_input("dotted_many"))]
fn decode(input: OverlayInput) -> Value {
    black_box(decode_request::<Value>(black_box(&input.query), black_box(input.body), RequestBodyKind::Whole).unwrap())
}

fn repeated_input() -> OverlayInput {
    OverlayInput {
        body: br#"{"tags":["body"],"includeArchived":true,"options":{"enabled":true}}"#,
        query: vec![("tags", "one"), ("tags", "two"), ("include_archived", "false")],
    }
}

#[metabench::benchmark(REPEATED, OVERLAY, "typed", gungraun_setup = verified_overlay)]
#[bench::repeated(repeated_input())]
fn decode_repeated(input: OverlayInput) -> SearchShelvesRequest {
    black_box(decode_request::<SearchShelvesRequest>(black_box(&input.query), black_box(input.body), RequestBodyKind::Whole).unwrap())
}

#[derive(Serialize)]
struct Payload {
    name: String,
}

struct FrameInput {
    items: Vec<Result<Payload, rest_over_grpc::handling::Status>>,
    encoding: StreamEncoding,
}

fn frame_input(encoding: StreamEncoding, count: usize, size: usize, spike: bool) -> FrameInput {
    let items = (0..count)
        .map(|i| {
            let len = if spike && i % 32 == 31 { 4096 } else { size };
            Ok(Payload { name: "x".repeat(len) })
        })
        .collect();
    FrameInput { items, encoding }
}

#[metabench::benchmark(FRAMES, FRAMING, "encode", gungraun_setup = verified_frame)]
#[bench::json_small_1(frame_input(StreamEncoding::JsonArray, 1, 16, false))]
#[bench::json_medium_128(frame_input(StreamEncoding::JsonArray, 128, 256, false))]
#[bench::json_large_2048(frame_input(StreamEncoding::JsonArray, 2048, 16, false))]
#[bench::json_spike_128(frame_input(StreamEncoding::JsonArray, 128, 16, true))]
#[bench::ndjson_small_1(frame_input(StreamEncoding::NdJson, 1, 16, false))]
#[bench::ndjson_medium_128(frame_input(StreamEncoding::NdJson, 128, 256, false))]
#[bench::ndjson_large_2048(frame_input(StreamEncoding::NdJson, 2048, 16, false))]
#[bench::ndjson_spike_128(frame_input(StreamEncoding::NdJson, 128, 16, true))]
#[bench::sse_small_1(frame_input(StreamEncoding::Sse, 1, 16, false))]
#[bench::sse_medium_128(frame_input(StreamEncoding::Sse, 128, 256, false))]
#[bench::sse_large_2048(frame_input(StreamEncoding::Sse, 2048, 16, false))]
#[bench::sse_spike_128(frame_input(StreamEncoding::Sse, 128, 16, true))]
fn encode(input: FrameInput) -> Vec<u8> {
    let frames: Vec<Vec<u8>> = block_on(
        encode_frames(futures::stream::iter(input.items), black_box(input.encoding))
            .map(|frame| frame.unwrap())
            .collect(),
    );
    black_box(frames.concat())
}

#[metabench::benchmark(FIRST, FRAMING, "first", gungraun_setup = verified_frame)]
#[bench::json(frame_input(StreamEncoding::JsonArray, 1, 16, false))]
#[bench::ndjson(frame_input(StreamEncoding::NdJson, 1, 16, false))]
#[bench::sse(frame_input(StreamEncoding::Sse, 1, 16, false))]
fn first_frame(input: FrameInput) -> Vec<u8> {
    let frames = encode_frames(futures::stream::iter(input.items), black_box(input.encoding));
    black_box(block_on(std::pin::pin!(frames).next()).unwrap().unwrap())
}

fn verified_overlay(input: OverlayInput) -> OverlayInput {
    verify();
    input
}

fn verified_frame(input: FrameInput) -> FrameInput {
    verify();
    input
}

fn verify() {
    for case in ["body_only", "flat_small", "flat_many", "dotted_small", "dotted_many"] {
        let decoded = decode(overlay_input(case));
        assert!(decoded.is_object(), "{case}");
        if case.starts_with("flat") {
            assert_eq!(decoded["k0"], "query");
        }
        let repeated = decode_repeated(repeated_input());
        assert_eq!(repeated.tags, ["one", "two"]);
        assert!(!repeated.include_archived);
        if case.starts_with("dotted") {
            assert!(decoded["options"]["enabled"] == "true" || decoded["options"]["enabled"] == true);
        }
    }
    for encoding in [StreamEncoding::JsonArray, StreamEncoding::NdJson, StreamEncoding::Sse] {
        let body = encode(frame_input(encoding, 2, 16, false));
        let text = std::str::from_utf8(&body).unwrap();
        match encoding {
            StreamEncoding::JsonArray => assert_eq!(serde_json::from_slice::<Vec<Value>>(&body).unwrap().len(), 2),
            StreamEncoding::NdJson => assert_eq!(text.lines().count(), 2),
            StreamEncoding::Sse => assert_eq!(text.matches("data: ").count(), 2),
            _ => panic!("unexpected stream encoding"),
        }
        assert_eq!(text.matches(&"x".repeat(16)).count(), 2);
    }
}

fn criterion_benchmarks(c: &mut Criterion) {
    verify();
    let mut overlay = c.benchmark_group(DECODE.group_name());
    for case in ["body_only", "flat_small", "flat_many", "dotted_small", "dotted_many"] {
        overlay.bench_function(BenchmarkId::new(DECODE.benchmark_name(), case), |b| {
            b.iter_batched(|| overlay_input(case), decode, BatchSize::SmallInput);
        });
    }
    overlay.bench_function(BenchmarkId::new(REPEATED.benchmark_name(), "repeated"), |b| {
        b.iter_batched(repeated_input, decode_repeated, BatchSize::SmallInput);
    });
    for shape in ["flat", "boolean", "dotted", "nested", "overlap", "escaped", "list"] {
        let widths: &[usize] = if matches!(shape, "list" | "escaped") {
            &[8]
        } else {
            &[1, 8, 9, 64, 128]
        };
        for &width in widths {
            verified_typed(typed_input(shape, width));
            overlay.bench_function(BenchmarkId::new(WIDTH.benchmark_name(), format!("{shape}_{width}")), |b| {
                b.iter_batched(|| typed_input(shape, width), decode_width, BatchSize::SmallInput);
            });
        }
    }
    for width in [1, 8, 9, 64, 128] {
        let path = verified_generated(generated_input(width));
        overlay.bench_function(BenchmarkId::new(GENERATED_WIDTH.benchmark_name(), format!("fields_{width}")), |b| {
            b.iter(|| generated_width(&path));
        });
    }
    overlay.finish();
    let mut framing = c.benchmark_group(FRAMES.group_name());
    for (name, encoding) in [
        ("json", StreamEncoding::JsonArray),
        ("ndjson", StreamEncoding::NdJson),
        ("sse", StreamEncoding::Sse),
    ] {
        framing.throughput(Throughput::Elements(1));
        framing.bench_function(BenchmarkId::new(FIRST.benchmark_name(), name), |b| {
            b.iter_batched(|| frame_input(encoding, 1, 16, false), first_frame, BatchSize::SmallInput);
        });
        for (shape, count, size, spike) in [
            ("small_1", 1, 16, false),
            ("medium_128", 128, 256, false),
            ("large_2048", 2048, 16, false),
            ("spike_128", 128, 16, true),
        ] {
            framing.throughput(Throughput::Elements(count as u64));
            framing.bench_function(BenchmarkId::new(FRAMES.benchmark_name(), format!("{name}_{shape}")), |b| {
                b.iter_batched(|| frame_input(encoding, count, size, spike), encode, BatchSize::SmallInput);
            });
        }
    }
    framing.finish();
}

metabench::main!(
    criterion = criterion_benchmarks,
    benchmarks = [DECODE, REPEATED, WIDTH, GENERATED_WIDTH, FRAMES, FIRST]
);
