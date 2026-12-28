// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! In-memory protocol, overlay, and streaming regression oracles.

use std::collections::BTreeMap;

use futures::executor::block_on;
use futures::{StreamExt, stream};
use http::{HeaderMap, HeaderValue, StatusCode, header};
use rest_over_grpc::codegen_helpers::{
    QueryPairs, RequestBodyKind, ResponseBodyKind, decode_request, decode_request_with_fields, encode_frames, encode_response,
    parse_path_enum_value, parse_path_field, parse_query, parse_reserved_path_enum_value, parse_reserved_path_field, split_query,
};
use rest_over_grpc::handling::{Code, Context, Status};
use rest_over_grpc::transcoding::{HttpResponse, StreamEncoding, StreamingResponse};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

mod support;

#[test]
fn http_delivers_one_frame_and_cancels_on_drop() {
    use bytes::Bytes;
    use futures_util::FutureExt as _;
    use http_body_util::Empty;
    use rest_over_grpc::serving::serve_http_fn;

    support::check_first_frame(|response| {
        let request = http::Request::new(Empty::<Bytes>::new());
        serve_http_fn(request, |_, _, _, _| std::future::ready(response))
            .now_or_never()
            .unwrap()
            .into_body()
    });
}

#[test]
fn enum_lookup_uses_decoded_query_fields_and_charges_raw_bytes() {
    let lookup = |message, key: &str, value: &str| match (message, key, value) {
        (0, "genre name" | "genre", "INF") => Some(i32::MIN),
        _ => None,
    };
    for key in ["genre+name", "genre%20name", "genre"] {
        let query = format!("{key}=%49NF&pad=");
        let query = format!("{query}{}", "x".repeat(16 * 1024 - query.len()));
        let pairs = QueryPairs::parse_limited(&query).unwrap();
        let result =
            decode_request_with_fields::<Value>(pairs.as_slice(), b"", RequestBodyKind::None, |_, key| key, |_, _| None, lookup).unwrap();
        let field = if key == "genre" { "genre" } else { "genre name" };
        assert_eq!(result[field], i32::MIN);
        let strings = decode_request_with_fields::<BTreeMap<String, String>>(
            pairs.as_slice(),
            b"",
            RequestBodyKind::None,
            |_, key| key,
            |_, _| None,
            lookup,
        )
        .unwrap();
        assert_eq!(strings[field], "INF");
    }
    // Without URI separators these pairs still cost 16 KiB + 1 raw byte,
    // but replacing `%49` with `I` puts the decoded total below the limit.
    let pad = "x".repeat(16 * 1024 + 1 - "genre".len() - "%49NF".len() - "pad".len());
    let error = decode_request_with_fields::<Value>(
        &[("genre", "%49NF"), ("pad", &pad)],
        b"",
        RequestBodyKind::None,
        |_, key| key,
        |_, _| None,
        lookup,
    )
    .unwrap_err();
    assert_eq!(error.code(), Code::InvalidArgument);
    assert_eq!(
        error.to_string(),
        "invalid request structure: query exceeds the request query size limit"
    );

    for (key, value, part) in [("genre%zz", "INF", "name"), ("genre", "%zz", "value")] {
        let error = decode_request_with_fields::<Value>(&[(key, value)], b"", RequestBodyKind::None, |_, key| key, |_, _| None, lookup)
            .unwrap_err();
        assert_eq!(error.code(), Code::InvalidArgument);
        assert_eq!(
            error.to_string(),
            format!(
                "request did not match the expected message: query parameter {part} contains malformed percent encoding or invalid UTF-8"
            )
        );
    }
}

#[test]
fn descriptor_aliases_override_body_fields_in_their_own_message_only() {
    let decode = |key: &str, body: &[u8]| {
        decode_request_with_fields::<Value>(
            &[(key, "new")],
            body,
            RequestBodyKind::Whole,
            |message, name| match (message, name) {
                (0, "book_id") => "record_key",
                (1, "book_id") => "entry_id",
                _ => name,
            },
            |message, key| (message == 0 && key == "entry").then_some((1, false)),
            |_, _, _| None,
        )
    };
    assert_eq!(decode("book_id", br#"{"record_key":"old"}"#).unwrap(), json!({"record_key":"new"}));
    assert_eq!(decode("record_key", br#"{"book_id":"old"}"#).unwrap(), json!({"record_key":"new"}));
    assert_eq!(
        decode("recordKey", br#"{"record_key":"keep"}"#).unwrap(),
        json!({"record_key":"keep","recordKey":"new"})
    );
    assert_eq!(
        decode("entry.entryId", br#"{"entry":{"book_id":"keep"}}"#).unwrap(),
        json!({"entry":{"book_id":"keep","entryId":"new"}})
    );
    assert_eq!(
        decode("entry%2ebook_id", br#"{"entry":{"entry_id":"old","record_key":"keep"}}"#).unwrap(),
        json!({"entry":{"entry_id":"new","record_key":"keep"}})
    );
    // An unknown path must not inherit the root or a sibling message's aliases.
    assert_eq!(
        decode("unknown.entry.book_id", br#"{"unknown":{"entry":{"record_key":"keep"}}}"#).unwrap(),
        json!({"unknown":{"entry":{"record_key":"keep","book_id":"new"}}})
    );
    for key in ["book_id", "entry.book_id"] {
        for (first, second) in [("book_id", "record_key"), ("record_key", "book_id")] {
            let body = format!("{{\"{first}\":\"a\",\n\"{second}\":\"b\"}}");
            let status = decode(key, body.as_bytes()).unwrap_err().into_status();
            assert_eq!(status.code(), Code::InvalidArgument);
            assert_eq!(
                status.message(),
                format!(
                    "invalid request structure: request body contains a duplicate field \"book_id\": \
                     first supplied as {first:?}, repeated as {second:?} at line 2 column {}",
                    second.len() + 2
                )
            );
        }
        let error = decode(key, br#"{"book_id":"a","record_key":}"#).unwrap_err();
        assert!(error.to_string().starts_with("invalid request body JSON:"), "{error}");
    }
}

#[test]
fn query_overrides_bind_to_request_types_that_only_accept_json_names() {
    #[derive(Deserialize)]
    struct Record {
        record_key: String,
        child: Option<Box<Self>>,
    }

    for (key, root, child) in [
        ("book_id", "new", "nested"),
        ("book%5Fid", "new", "nested"),
        ("child_node.book_id", "root", "new"),
    ] {
        let request = decode_request_with_fields::<Record>(
            &[(key, "new")],
            br#"{"record_key":"root","child":{"record_key":"nested"}}"#,
            RequestBodyKind::Whole,
            |_, key| match key {
                "book_id" => "record_key",
                "child_node" => "child",
                _ => key,
            },
            |_, key| matches!(key, "child_node" | "child").then_some((0, false)),
            |_, _, _| None,
        )
        .unwrap();
        assert_eq!(request.record_key, root);
        assert_eq!(request.child.unwrap().record_key, child);
    }
}

#[test]
fn repeated_aliases_share_a_query_field_before_and_after_indexing() {
    for width in [0, 8] {
        let mut query = vec![("book_ids", "first"), ("record_keys", "second")];
        for key in &["a", "b", "c", "d", "e", "f", "g", "h"][..width] {
            query.push((key, "pad"));
        }
        query.extend([
            ("record_keys", "third"),
            ("book_ids", "fourth"),
            ("new_ids", "fifth"),
            ("newKeys", "sixth"),
        ]);
        let result = decode_request_with_fields::<BTreeMap<String, Vec<String>>>(
            &query,
            b"",
            RequestBodyKind::None,
            |_, key| match key {
                "book_ids" => "record_keys",
                "new_ids" => "newKeys",
                _ => key,
            },
            |_, _| None,
            |_, _, _| None,
        )
        .unwrap();
        assert_eq!(result["record_keys"], ["first", "second", "third", "fourth"]);
        assert_eq!(result["newKeys"], ["fifth", "sixth"]);
    }
}

#[test]
fn nested_aliases_group_values_under_the_json_name_in_either_order() {
    for (first, second) in [("entry.book%5Fids", "entry.recordKeys"), ("entry.recordKeys", "entry.book_ids")] {
        let result = decode_request_with_fields::<BTreeMap<String, BTreeMap<String, Vec<String>>>>(
            &[(first, "one"), (second, "two")],
            br#"{"entry":{"recordKeys":["old"]}}"#,
            RequestBodyKind::Whole,
            |message, key| if message == 1 && key == "book_ids" { "recordKeys" } else { key },
            |message, key| (message == 0 && key == "entry").then_some((1, false)),
            |_, _, _| None,
        )
        .unwrap();
        assert_eq!(result["entry"].len(), 1);
        assert_eq!(result["entry"]["recordKeys"], ["one", "two"]);
    }
}

#[test]
fn manual_nested_message_using_a_map_visitor_keeps_query_precedence() {
    #[derive(Deserialize)]
    struct Request {
        entry: Entry,
    }
    #[derive(Deserialize)]
    struct Entry {
        #[serde(alias = "bookId")]
        book_id: String,
        #[serde(flatten)]
        extra: BTreeMap<String, String>,
    }

    let request = decode_request::<Request>(
        &[("entry.book_id", "new")],
        br#"{"entry":{"bookId":"old","title":"retained"}}"#,
        RequestBodyKind::Whole,
    )
    .unwrap();
    assert_eq!(request.entry.book_id, "new");
    assert_eq!(request.entry.extra["title"], "retained");
}

#[test]
fn nested_map_keys_are_literal_but_message_fields_still_accept_aliases() {
    #[derive(Debug, Deserialize)]
    struct Request {
        labels: BTreeMap<String, String>,
        entries: BTreeMap<String, Entry>,
    }
    #[derive(Debug, Deserialize)]
    struct Entry {
        #[serde(alias = "bookId")]
        book_id: String,
    }
    let query = [
        ("labels.book_id", "query"),
        ("labels.example%2Ecom", "domain"),
        ("labels.book%5Fid%2Ecom", "dotted"),
        ("entries.first.book_id", "new"),
        ("entries%2Eexample%2ecom.book_id", "nested"),
    ];
    let decode = |body: &[u8]| {
        decode_request_with_fields::<Request>(
            &query,
            body,
            RequestBodyKind::Whole,
            |id, key| if id == 2 && key == "book_id" { "bookId" } else { key },
            |message, key| match (message, key) {
                (0, "labels" | "entries") => Some((1, true)),
                (1, _) => Some((2, false)),
                _ => None,
            },
            |_, _, _| None,
        )
    };
    let body = br#"{"labels":{"bookId":"body","book_id":"old","bookId.com":"keep"},"entries":{"first":{"bookId":"old"}}}"#;
    let request = decode(body).unwrap();
    assert_eq!(request.labels["bookId"], "body");
    assert_eq!(request.labels["book_id"], "query");
    assert_eq!(request.labels["example.com"], "domain");
    assert_eq!(request.labels["book_id.com"], "dotted");
    assert_eq!(request.labels["bookId.com"], "keep");
    assert_eq!(request.entries["first"].book_id, "new");
    assert_eq!(request.entries["example.com"].book_id, "nested");

    for body in [
        br#"{"labels":{"book_id":"a","book_id":"b"},"entries":{}}"#.as_slice(),
        br#"{"labels":{},"entries":{"first":{"bookId":"a","book_id":"b"}}}"#,
    ] {
        let error = decode(body).unwrap_err();
        assert!(error.to_string().contains("duplicate field"), "{error}");
    }
}

#[test]
fn reserved_path_keeps_literal_plus_and_encoded_slash() {
    for (input, expected) in [("a+b", "a+b"), ("a+%2Fb%2f+%2B", "a+%2Fb%2f++")] {
        assert_eq!(parse_reserved_path_field::<String>(input).unwrap(), expected);
    }
}

#[test]
fn nested_query_rejects_malformed_value() {
    for query in [
        &[("nested.value", "%GG")][..],
        &[("nested.value", "valid"), ("nested.%76alue", "%GG")],
    ] {
        let error = decode_request::<Value>(query, b"", RequestBodyKind::None).unwrap_err();
        assert_eq!(error.code(), Code::InvalidArgument);
        assert!(!error.to_string().is_empty());
    }
}

#[test]
fn accept_ignored_parameters_do_not_hide_later_quality() {
    for parameter in ["unknown", "charset=utf-8", "flag; charset=utf-8"] {
        let input = format!("text/event-stream; {parameter}; q=0");
        assert_eq!(StreamEncoding::from_accept(&input), StreamEncoding::JsonArray, "{input}");
    }
    for parameter in ["q", "q=0.1;q=0.2", "q=0.x", "q=0.+5", "q=2", "q=0.0001"] {
        assert_eq!(
            StreamEncoding::from_accept(format!("text/event-stream;{parameter}")),
            StreamEncoding::JsonArray
        );
    }
}

#[test]
fn query_flags_preserve_empty_values_and_pair_order() {
    let pairs = QueryPairs::parse_limited("flag&explicit=&next=7&flag&&").unwrap();
    assert_eq!(pairs.as_slice(), [("flag", ""), ("explicit", ""), ("next", "7"), ("flag", "")]);
}

#[test]
fn stream_selected_field_serialization_failure_is_status_not_panic() {
    for encoding in [StreamEncoding::JsonArray, StreamEncoding::NdJson, StreamEncoding::Sse] {
        let response = StreamingResponse::encode_response(
            stream::iter([Ok::<_, Status>(Bad)]),
            encoding,
            ResponseBodyKind::Field {
                name: "value",
                default: "null",
            },
        );
        let frames = block_on(response.into_frames().collect::<Vec<_>>());
        assert_eq!(frames.len(), 1);
        let error = frames[0].as_ref().unwrap_err();
        assert_eq!(error.code(), Code::Internal);
        assert!(error.message().contains("deliberate serialization failure"));
    }
}

#[test]
fn accept_negotiates_owned_and_borrowed_strings() {
    let values = vec![
        String::from("text/plain, TEXT/EVENT-STREAM;q=0.8"),
        String::from("Application/JSONL;q=0.8"),
    ];
    assert_eq!(StreamEncoding::from_accept_values(&values), StreamEncoding::Sse);
    assert_eq!(StreamEncoding::from_accept_values(values), StreamEncoding::Sse);
    assert_eq!(
        StreamEncoding::from_accept(String::from("Application/JSONL")),
        StreamEncoding::NdJson
    );
}

#[test]
fn accept_quality_grammar_order_and_multiline() {
    for (values, expected) in [
        (vec!["TEXT/EVENT-STREAM ; Q = 0.123"], StreamEncoding::Sse),
        (vec!["application/json;q=0.099,text/event-stream;q=0.1"], StreamEncoding::Sse),
        (
            vec!["application/json;q=0.999", "application/jsonl;q=1.000"],
            StreamEncoding::NdJson,
        ),
        (vec!["text/event-stream;q=1.,application/json;q=1"], StreamEncoding::Sse),
        (
            vec!["application/x-ndjson;q=0.001,text/event-stream;q=0.000"],
            StreamEncoding::NdJson,
        ),
        (vec!["application/jsonl;q=0.3,text/event-stream;q=0.3"], StreamEncoding::NdJson),
        (vec!["text/event-stream; charset=utf-8; ignored; q=1"], StreamEncoding::Sse),
        (vec!["text/event-stream;q=0", "application/x-ndjson;q=0"], StreamEncoding::JsonArray),
        (vec!["text/plain;q=1,text/event-stream;q=0.2"], StreamEncoding::Sse),
        (vec!["application/*;q=1,text/event-stream;q=0.9"], StreamEncoding::JsonArray),
        (vec!["text/event-stream;q=1,application/jsonl"], StreamEncoding::Sse),
        (vec!["application/jsonl,text/event-stream;q=1"], StreamEncoding::NdJson),
        (vec!["*/*;q=1,text/event-stream;q=0.9"], StreamEncoding::JsonArray),
    ] {
        assert_eq!(StreamEncoding::from_accept_values(values), expected);
    }
    for quality in ["", "q", "-1", "2", "01", ".1", "0.x", "0.0001", "1.001", "NaN", "0.1;q=0.2"] {
        let accept = format!("text/event-stream;q={quality},application/x-ndjson;q=0.001");
        assert_eq!(StreamEncoding::from_accept(&accept), StreamEncoding::NdJson, "{quality}");
    }
    assert_eq!(
        StreamEncoding::from_accept("text/event-stream;q,application/jsonl"),
        StreamEncoding::NdJson
    );
}

#[test]
fn frames_are_exact_and_fuse_after_errors() {
    for (encoding, frames) in [
        (StreamEncoding::JsonArray, vec![b"[1".to_vec(), b",2".to_vec(), b"]".to_vec()]),
        (StreamEncoding::NdJson, vec![b"1\n".to_vec(), b"2\n".to_vec()]),
        (StreamEncoding::Sse, vec![b"data: 1\n\n".to_vec(), b"data: 2\n\n".to_vec()]),
    ] {
        let first_frame = frames[0].clone();
        let actual = block_on(encode_frames(stream::iter([Ok::<_, Status>(1), Ok(2)]), encoding).collect::<Vec<_>>());
        assert_eq!(actual, frames.into_iter().map(Ok).collect::<Vec<_>>());
        let input = stream::iter([Ok(1), Err(Status::new(Code::Aborted, "mid-stream")), Ok(99)]);
        let actual = block_on(encode_frames(input, encoding).collect::<Vec<_>>());
        assert_eq!(actual.len(), 2);
        assert_eq!(actual[0], Ok(first_frame));
        assert_eq!(actual[1], Err(Status::new(Code::Aborted, "mid-stream")));
        let empty = block_on(encode_frames(stream::empty::<Result<u32, Status>>(), encoding).collect::<Vec<_>>());
        assert_eq!(
            empty,
            if encoding == StreamEncoding::JsonArray {
                vec![Ok(b"[]".to_vec())]
            } else {
                vec![]
            }
        );
    }
}

#[test]
fn stream_frame_capacity_clamps() {
    let frames = block_on(encode_frames(stream::iter([Ok::<_, Status>(1), Ok(2)]), StreamEncoding::NdJson).collect::<Vec<_>>());
    assert_eq!(frames[0].as_ref().unwrap().capacity(), 136);
    assert_eq!(frames[1].as_ref().unwrap().capacity(), 136);
    if !cfg!(miri) {
        let frames = block_on(
            encode_frames(
                stream::iter([Ok::<_, Status>("x".repeat(70_000)), Ok("small".into()), Ok("last".into())]),
                StreamEncoding::NdJson,
            )
            .collect::<Vec<_>>(),
        );
        assert_eq!(frames[1].as_ref().unwrap().capacity(), 65_536);
        assert_eq!(frames[2].as_ref().unwrap().capacity(), 136);
        assert_eq!(frames[1].as_ref().unwrap().as_slice(), b"\"small\"\n");
    }
}

#[test]
fn stream_frame_capacity_reuses_the_previous_encoded_length() {
    let frames = block_on(
        encode_frames(
            stream::iter([Ok::<_, Status>("x".repeat(256)), Ok("short".into())]),
            StreamEncoding::NdJson,
        )
        .collect::<Vec<_>>(),
    );

    assert!(frames[1].as_ref().unwrap().capacity() >= frames[0].as_ref().unwrap().len());
}

struct Bad;
impl Serialize for Bad {
    fn serialize<S: serde::Serializer>(&self, _: S) -> Result<S::Ok, S::Error> {
        Err(serde::ser::Error::custom("deliberate serialization failure"))
    }
}

#[test]
fn selected_map_field_returns_value_fallback_serialization_errors_without_panicking() {
    use std::collections::BTreeMap;

    let message = BTreeMap::from([("selected", (Bad, 1_u8))]);
    let error = encode_response(
        &message,
        ResponseBodyKind::Field {
            name: "selected",
            default: "null",
        },
    )
    .unwrap_err();
    assert_eq!(error.code(), Code::Internal);
    // Intentional implementation-detail check: fallback serialization must retain the JSON cause.
    assert!(
        std::iter::successors(Some(&error as &(dyn std::error::Error + 'static)), |error| {
            std::error::Error::source(*error)
        })
        .any(<dyn std::error::Error + 'static>::is::<serde_json::Error>)
    );
}

#[test]
fn direct_flat_overlay_keeps_an_empty_json_object_key() {
    let query = [("", "37")];
    assert_eq!(
        decode_request::<Value>(&query, b"", RequestBodyKind::None).unwrap(),
        json!({"": 37})
    );
    assert_eq!(
        decode_request::<Value>(&query, br#"{"keep":11,"":5}"#, RequestBodyKind::Whole).unwrap(),
        json!({"keep": 11, "": 37})
    );
}

struct DuplicateTarget;
impl Serialize for DuplicateTarget {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut state = serializer.serialize_struct("Response", 2)?;
        state.serialize_field("selected", &17)?;
        state.serialize_field("selected", &29)?;
        state.end()
    }
}

#[derive(Serialize)]
struct Response {
    ignored: Bad,
    selected: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    absent: Option<u32>,
}

#[test]
fn response_field_selection_fallback_and_failures() {
    let response = Response {
        ignored: Bad,
        selected: 37,
        absent: None,
    };
    let kind = ResponseBodyKind::Field {
        name: "selected",
        default: "0",
    };
    assert_eq!(encode_response(&response, kind).unwrap(), b"37");
    assert_eq!(encode_response(&Some(response), kind).unwrap(), b"37");
    assert_eq!(encode_response(&json!({"selected": [1,2]}), kind).unwrap(), b"[1,2]");
    assert_eq!(encode_response(&DuplicateTarget, kind).unwrap(), b"17");
    assert_eq!(
        encode_response(
            &Response {
                ignored: Bad,
                selected: 37,
                absent: None
            },
            ResponseBodyKind::Field {
                name: "absent",
                default: "null"
            }
        )
        .unwrap(),
        b"null"
    );
    let error = encode_response(
        &Response {
            ignored: Bad,
            selected: 37,
            absent: None,
        },
        ResponseBodyKind::Field {
            name: "ignored",
            default: "null",
        },
    )
    .unwrap_err();
    assert_eq!(error.code(), Code::Internal);
    // Intentional implementation-detail check: field serialization must retain the JSON cause.
    assert!(
        std::iter::successors(Some(&error as &(dyn std::error::Error + 'static)), |error| {
            std::error::Error::source(*error)
        })
        .any(<dyn std::error::Error + 'static>::is::<serde_json::Error>)
    );
    let error = encode_response(&Bad, kind).unwrap_err();
    assert_eq!(error.code(), Code::Internal);
    assert!(error.to_string().contains("deliberate serialization failure"));
    for message in [json!(true), json!(12), json!("text"), json!([]), Value::Null, json!({"other": 1})] {
        let error = encode_response(&message, kind).unwrap_err();
        assert_eq!(error.code(), Code::Internal);
        assert!(!error.to_string().is_empty());
    }
    let frames = block_on(
        StreamingResponse::encode_response(
            stream::iter([Ok::<_, Status>(json!({"selected": 7})), Ok(json!({"selected": 9}))]),
            StreamEncoding::JsonArray,
            kind,
        )
        .into_frames()
        .collect::<Vec<_>>(),
    );
    assert_eq!(frames, [Ok(b"[7".to_vec()), Ok(b",9".to_vec()), Ok(b"]".to_vec())]);
    for encoding in [StreamEncoding::JsonArray, StreamEncoding::NdJson, StreamEncoding::Sse] {
        let frames = block_on(encode_frames(stream::iter([Ok::<_, Status>(Bad), Ok(Bad)]), encoding).collect::<Vec<_>>());
        assert_eq!(frames.len(), 1);
        let error = frames[0].as_ref().unwrap_err();
        assert_eq!(error.code(), Code::Internal);
        assert!(error.message().contains("deliberate serialization failure"));
    }
}

#[derive(Debug, Deserialize, PartialEq)]
struct Nested {
    value: String,
    number: u32,
}
#[derive(Debug, Deserialize, PartialEq)]
struct Request {
    nested: Nested,
    enabled: bool,
    values: Vec<i32>,
    optional: Option<String>,
}

#[test]
fn overlay_body_query_nested_repeated_and_names() {
    let body = br#"{"nested":{"value":"body","number":7},"enabled":false,"values":[99],"optional":"body"}"#;
    let query = [
        ("nested%2Evalue", "caf%C3%A9+%2B"),
        ("enabled", "true"),
        ("values", "-2"),
        ("values", "3"),
        ("optional", ""),
    ];
    let request: Request = decode_request(&query, body, RequestBodyKind::Whole).unwrap();
    assert_eq!(
        request,
        Request {
            nested: Nested {
                value: "café +".into(),
                number: 7
            },
            enabled: true,
            values: vec![-2, 3],
            optional: Some(String::new())
        }
    );
    let request: Request = decode_request(
        &[("nested.number", "42"), ("enabled", "false"), ("values", "4")],
        br#"{"value":"field","number":0}"#,
        RequestBodyKind::Field("nested"),
    )
    .unwrap();
    assert_eq!(
        request.nested,
        Nested {
            value: "field".into(),
            number: 42
        }
    );
    assert_eq!(request.values, [4]);
    let value: Value = decode_request(
        &[("foo_bar", "query"), ("nested.foo_bar", "new")],
        br#"{"fooBar":"body","foobar":"distinct","nested":{"fooBar":"old","other":1}}"#,
        RequestBodyKind::Whole,
    )
    .unwrap();
    assert!(value.get("fooBar").is_none());
    assert_eq!(value["foo_bar"], "query");
    assert_eq!(value["foobar"], "distinct");
    assert_eq!(value["nested"]["foo_bar"], "new");
    assert!(value["nested"].get("fooBar").is_none());
    assert_eq!(value["nested"]["other"], 1);
    let pairs = (0..12).map(|i| (format!("k{i}"), i.to_string())).collect::<Vec<_>>();
    let mut query = pairs.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect::<Vec<_>>();
    query.push(("k2", "20"));
    let map: BTreeMap<String, Vec<u32>> = decode_request(&query, b"", RequestBodyKind::None).unwrap();
    assert_eq!(map.len(), 12);
    assert_eq!(map["k2"], [2, 20]);
    assert_eq!(map["k11"], [11]);
}

#[test]
fn invalid_query_scalars_reject_otherwise_complete_requests() {
    #[derive(Debug, Deserialize)]
    struct Filters {
        enabled: bool,
        threshold: f32,
    }
    let decode = |flag, threshold| decode_request::<Filters>(&[("enabled", flag), ("threshold", threshold)], b"", RequestBodyKind::None);
    let valid = decode("false", "1.25").unwrap();
    assert!(!valid.enabled);
    assert_eq!(valid.threshold.to_bits(), 1.25_f32.to_bits());
    for (error, detail) in [
        (decode("not-bool", "1.25").unwrap_err(), "expected true or false"),
        (decode("false", "3.5e38").unwrap_err(), "float is out of range"),
    ] {
        assert_eq!(error.code(), Code::InvalidArgument);
        assert!(error.to_string().contains(detail), "{error}");
    }
}

#[test]
fn overlay_rejects_conflicts_duplicates_and_bad_values() {
    for (query, body) in [
        (vec![("x", "1"), ("x.child", "2")], b"".as_slice()),
        (vec![("x.child", "2"), ("x", "1")], b"".as_slice()),
        (vec![("x", "1")], br#"{"foo_bar":1,"fooBar":2}"#.as_slice()),
        (vec![("x.child", "2")], br#"{"x":1}"#.as_slice()),
        (vec![("x", "1")], b"[]".as_slice()),
        (vec![("x", "1")], br#"{"x":0} garbage"#.as_slice()),
        (vec![("%GG", "1")], b"".as_slice()),
        (vec![("x", "%FF")], b"".as_slice()),
    ] {
        let error = decode_request::<Value>(&query, body, RequestBodyKind::Whole).unwrap_err();
        assert_eq!(error.code(), Code::InvalidArgument);
        assert!(!error.to_string().is_empty());
    }
    for value in ["+1", "01.2", ".5", "1e999", "inf", "-inf", "nan"] {
        let error = decode_request::<BTreeMap<String, f64>>(&[("x", value)], b"", RequestBodyKind::None).unwrap_err();
        assert_eq!(error.code(), Code::InvalidArgument, "{value}");
    }
    for value in [".5", "%2Boops", "-oops"] {
        let error = decode_request::<Value>(&[("x", value)], b"", RequestBodyKind::None).unwrap_err();
        assert_eq!(error.code(), Code::InvalidArgument, "{value}");
        assert!(!error.to_string().is_empty());
    }
    let error = decode_request::<BTreeMap<String, String>>(&[("x", "1"), ("x", "2")], b"", RequestBodyKind::None).unwrap_err();
    assert_eq!(error.code(), Code::InvalidArgument);
    assert!(!error.to_string().is_empty());
    let deep = format!("{}leaf", "a.".repeat(63));
    let value: Value = decode_request(&[(&deep, "done")], b"", RequestBodyKind::None).unwrap();
    assert_eq!(value.pointer(&format!("/{}leaf", "a/".repeat(63))).unwrap(), "done");
    let deeper = format!("a.{deep}");
    assert!(
        decode_request::<Value>(&[(&deeper, "done")], b"", RequestBodyKind::None)
            .unwrap_err()
            .to_string()
            .contains("nested too deeply")
    );
}

#[test]
fn raw_query_and_decode_budget_boundaries() {
    assert_eq!(split_query("/p?a=b?c"), ("/p", Some("a=b?c")));
    assert_eq!(split_query("/p?"), ("/p", Some("")));
    assert_eq!(
        parse_query("&&a=x=y&flag&=empty&&").as_slice(),
        [("a", "x=y"), ("flag", ""), ("", "empty")]
    );
    if !cfg!(miri) {
        for (input, accepted) in [
            ("a=x&".repeat(128), true),
            ("a=x&".repeat(129), false),
            ("k".repeat(4096), true),
            ("k".repeat(4097), false),
            ("&".repeat(16384), true),
            ("&".repeat(16385), false),
        ] {
            assert_eq!(QueryPairs::parse_limited(&input).is_ok(), accepted);
        }
        let pairs = vec![("x", "1"); 128];
        let decoded: BTreeMap<String, Vec<u32>> = decode_request(&pairs, b"", RequestBodyKind::None).unwrap();
        assert_eq!(decoded["x"], vec![1; 128]);
        let too_many = vec![("x", "1"); 129];
        assert!(
            decode_request::<Value>(&too_many, b"", RequestBodyKind::None)
                .unwrap_err()
                .to_string()
                .contains("parameter count")
        );
        let name = "k".repeat(4096);
        assert_eq!(
            decode_request::<Value>(&[(&name, "x")], b"", RequestBodyKind::None).unwrap(),
            Value::Object(serde_json::Map::from_iter([(name.clone(), json!("x"))]))
        );
        assert!(
            decode_request::<Value>(&[(&format!("{name}k"), "x")], b"", RequestBodyKind::None)
                .unwrap_err()
                .to_string()
                .contains("field-name size")
        );
        let value = "x".repeat(16383);
        let decoded: BTreeMap<String, String> = decode_request(&[("k", &value)], b"", RequestBodyKind::None).unwrap();
        assert_eq!(decoded["k"], value);
        assert!(
            decode_request::<Value>(&[("k", &format!("{value}x"))], b"", RequestBodyKind::None)
                .unwrap_err()
                .to_string()
                .contains("query size")
        );
    }
}

#[test]
fn path_scalars_reserved_expansion_enum_and_bytes() {
    fn from_name(name: &str) -> Option<i32> {
        (name == "ACTIVE").then_some(7)
    }
    assert_eq!(parse_path_field::<String>("a%2Fb+c%25%C3%A9").unwrap(), "a/b+c%é");
    assert_eq!(parse_reserved_path_field::<String>("a%2fb%3F%23%25%41").unwrap(), "a%2fb?#%A");
    assert_eq!(parse_path_field::<Option<u32>>("%34%32").unwrap(), Some(42));
    for encoded in ["+/8=", "-_8=", "+/8", "-_8"] {
        assert_eq!(parse_path_field::<Vec<u8>>(encoded).unwrap(), [251, 255]);
        assert_eq!(parse_path_field::<bytes::Bytes>(encoded).unwrap().as_ref(), [251, 255]);
    }
    assert_eq!(parse_path_enum_value("%41CTIVE", from_name).unwrap(), 7);
    assert_eq!(parse_reserved_path_enum_value("%41CTIVE", from_name).unwrap(), 7);
    assert_eq!(parse_path_enum_value("-17", from_name).unwrap(), -17);
    assert_eq!(parse_reserved_path_enum_value("23", from_name).unwrap(), 23);
    for raw in ["%", "%0", "%G0", "%0G", "%FF"] {
        assert_eq!(parse_path_field::<String>(raw).unwrap_err().code(), Code::InvalidArgument);
        assert_eq!(parse_path_enum_value(raw, from_name).unwrap_err().code(), Code::InvalidArgument);
        assert_eq!(parse_reserved_path_field::<String>(raw).unwrap_err().code(), Code::InvalidArgument);
        assert_eq!(
            parse_reserved_path_enum_value(raw, from_name).unwrap_err().code(),
            Code::InvalidArgument
        );
    }
    assert!(
        parse_path_enum_value("UNKNOWN", from_name)
            .unwrap_err()
            .to_string()
            .contains("UNKNOWN")
    );
    assert!(
        parse_reserved_path_enum_value("UNKNOWN", from_name)
            .unwrap_err()
            .to_string()
            .contains("UNKNOWN")
    );
    assert_eq!(parse_path_field::<Vec<u8>>("%%bad").unwrap_err().code(), Code::InvalidArgument);
    assert!(parse_path_field::<bool>("true").unwrap());
    assert_eq!(parse_path_field::<bool>("True").unwrap_err().code(), Code::InvalidArgument);
    assert_eq!(parse_path_field::<i64>("-9223372036854775808").unwrap(), i64::MIN);
    assert_eq!(parse_path_field::<u64>("18446744073709551615").unwrap(), u64::MAX);
    assert!(parse_path_field::<f64>("NaN").unwrap().is_nan());
    assert_eq!(parse_path_field::<f32>("-Infinity").unwrap().to_bits(), f32::NEG_INFINITY.to_bits());
    for raw in ["inf", "+1", ".5", "01", "1e999"] {
        assert!(parse_path_field::<f64>(raw).is_err(), "{raw}");
    }
}

#[test]
fn context_and_wire_headers_preserve_repeats_strip_framing() {
    let mut request = HeaderMap::new();
    request.insert(header::AUTHORIZATION, HeaderValue::from_static("private-request"));
    let mut context = Context::new(request);
    context.insert_response_header(header::SET_COOKIE, HeaderValue::from_static("private-cookie"));
    let debug = format!("{context:?}");
    assert!(debug.contains("authorization"));
    assert!(debug.contains("set-cookie"));
    assert!(!debug.contains("private-request"));
    assert!(!debug.contains("private-cookie"));
    let mut extra = HeaderMap::new();
    for value in ["a=1", "b=2"] {
        extra.append(header::SET_COOKIE, HeaderValue::from_static(value));
    }
    extra.append(header::CONNECTION, HeaderValue::from_static("x-hop, close"));
    extra.append(header::CONNECTION, HeaderValue::from_static(" x-other "));
    for name in [
        "x-hop",
        "x-other",
        "content-length",
        "transfer-encoding",
        "te",
        "trailer",
        "upgrade",
        "proxy-authenticate",
        "proxy-authorization",
        "keep-alive",
        "proxy-connection",
    ] {
        extra.insert(name, HeaderValue::from_static("discard"));
    }
    extra.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/plain"));
    extra.insert(header::ETAG, HeaderValue::from_static("retain"));
    context.merge_response_headers(extra.clone());
    assert_eq!(context.response_headers().get_all(header::SET_COOKIE).iter().count(), 3);
    let mut unary = HttpResponse::ok_json(b"{}".to_vec());
    unary.merge_headers(context.into_response_headers());
    let http = unary.into_http();
    assert_eq!(http.headers()[header::CONTENT_TYPE], "application/json");
    assert_eq!(http.headers()[header::ETAG], "retain");
    assert_eq!(http.headers().get_all(header::SET_COOKIE).iter().count(), 3);
    for name in [
        "connection",
        "x-hop",
        "x-other",
        "content-length",
        "transfer-encoding",
        "te",
        "trailer",
        "upgrade",
        "proxy-authenticate",
        "proxy-authorization",
        "keep-alive",
        "proxy-connection",
    ] {
        assert!(!http.headers().contains_key(name), "{name}");
    }
    let mut streaming = StreamingResponse::encode(stream::empty::<Result<u32, Status>>(), StreamEncoding::Sse);
    streaming.merge_headers(extra);
    assert_eq!(streaming.headers().get_all(header::SET_COOKIE).iter().count(), 2);
    assert!(!streaming.headers().contains_key("x-hop"));
    let (content_type, headers, _) = streaming.into_parts();
    assert_eq!(content_type, "text/event-stream");
    assert_eq!(headers[header::ETAG], "retain");
    let error = HttpResponse::from_status(&Status::new(Code::PermissionDenied, "denied").with_detail(json!({"reason":"policy"})));
    assert_eq!(error.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        serde_json::from_slice::<Value>(error.body()).unwrap(),
        json!({"code":7,"message":"denied","details":[{"reason":"policy"}]})
    );
}

#[cfg(feature = "serving")]
#[test]
fn serving_incremental_body_and_stream_error() {
    use bytes::Bytes;
    use http_body::Frame;
    use http_body_util::{BodyExt, StreamBody};
    use rest_over_grpc::serving::serve_http_fn_with_max_body_bytes;

    for (max, expected) in [(5, StatusCode::OK), (4, StatusCode::PAYLOAD_TOO_LARGE)] {
        let frames = stream::iter([
            Ok::<_, std::io::Error>(Frame::data(Bytes::from_static(b"ab"))),
            Ok(Frame::trailers(HeaderMap::new())),
            Ok(Frame::data(Bytes::from_static(b"cde"))),
        ]);
        let request = http::Request::builder()
            .method("PATCH")
            .uri("/p?x=y")
            .header("x-request", "marker")
            .body(StreamBody::new(frames))
            .unwrap();
        let response = block_on(serve_http_fn_with_max_body_bytes(
            request,
            max,
            |method, uri, headers, body| async move {
                assert_eq!(method, "PATCH");
                assert_eq!(uri.to_string(), "/p?x=y");
                assert_eq!(headers["x-request"], "marker");
                assert_eq!(body, b"abcde".as_slice());
                HttpResponse::ok_json(body.to_vec())
            },
        ));
        assert_eq!(response.status(), expected);
        let body = block_on(response.into_body().collect()).unwrap().to_bytes();
        if max == 5 {
            assert_eq!(body, b"abcde".as_slice());
        }
    }
    let response = StreamingResponse::encode(
        stream::iter([Ok(1), Err(Status::new(Code::Aborted, "truncated")), Ok(99)]),
        StreamEncoding::JsonArray,
    );
    let request = http::Request::new(http_body_util::Empty::<Bytes>::new());
    let response = block_on(rest_over_grpc::serving::serve_http_fn(
        request,
        |_, _, _, _| async move { response },
    ));
    let error = block_on(response.into_body().collect()).unwrap_err();
    assert!(error.to_string().contains("truncated"));
}

#[test]
fn query_scalar_repeats_eof_and_precise_error_details() {
    // Both boolean values must parse individually so this row tests repeated-cardinality rejection.
    let error = decode_request::<BTreeMap<String, bool>>(&[("x", "true"), ("x", "false")], b"", RequestBodyKind::None).unwrap_err();
    assert_eq!(error.code(), Code::InvalidArgument);
    assert!(!error.to_string().is_empty());

    let pairs = [("x", "1"), ("x", "2")];
    macro_rules! repeated {
        ($($ty:ty),+ $(,)?) => {$(
            let error = decode_request::<BTreeMap<String, $ty>>(&pairs, b"", RequestBodyKind::None).unwrap_err();
            assert_eq!(error.code(), Code::InvalidArgument);
            assert!(!error.to_string().is_empty());
        )+};
    }
    repeated!(f32, f64, String, Value, Option<String>, u32);
    let error = decode_request::<BTreeMap<String, f32>>(&[("x", "1e39")], b"", RequestBodyKind::None).unwrap_err();
    assert_eq!(error.code(), Code::InvalidArgument);
    assert!(!error.to_string().is_empty());
    let decoded: BTreeMap<String, f32> = decode_request(
        &[
            ("finite", "1.25"),
            ("not_a_number", "NaN"),
            ("positive", "Infinity"),
            ("negative", "-Infinity"),
        ],
        b"",
        RequestBodyKind::None,
    )
    .unwrap();
    assert_eq!(decoded["finite"].to_bits(), 1.25_f32.to_bits());
    assert!(decoded["not_a_number"].is_nan());
    assert_eq!(decoded["positive"].to_bits(), f32::INFINITY.to_bits());
    assert_eq!(decoded["negative"].to_bits(), f32::NEG_INFINITY.to_bits());
    let decoded: BTreeMap<String, String> = decode_request(&[("a+b", "a+b"), ("plain", "retained")], b"", RequestBodyKind::None).unwrap();
    assert_eq!(
        decoded,
        BTreeMap::from([("a b".into(), "a b".into()), ("plain".into(), "retained".into())])
    );
    for kind in [RequestBodyKind::Whole, RequestBodyKind::Field("x")] {
        let error = decode_request::<Value>(&[], b"{", kind).unwrap_err();
        assert_eq!(error.code(), Code::InvalidArgument);
        assert!(!error.to_string().is_empty());
    }
    let error = decode_request::<Value>(&[("x", "1")], br#"{"nested":{"leaf":"#, RequestBodyKind::Whole).unwrap_err();
    assert_eq!(error.code(), Code::InvalidArgument);
    assert!(!error.to_string().is_empty());
    if !cfg!(miri) {
        for query in ["&".repeat(16385), "a=x&".repeat(129), "k".repeat(4097)] {
            let error = QueryPairs::parse_limited(&query).unwrap_err();
            assert_eq!(error.code(), Code::InvalidArgument);
            assert!(!error.to_string().is_empty());
        }
    }
    let missing = HttpResponse::not_found();
    assert_eq!(
        serde_json::from_slice::<Value>(missing.body()).unwrap()["code"],
        Code::NotFound.as_i32()
    );
    let mut headers = HeaderMap::new();
    headers.insert(header::AUTHORIZATION, HeaderValue::from_static("secret"));
    let context = Context::new(headers);
    let debug = format!("{context:?}");
    assert!(!debug.is_empty());
    assert!(!debug.contains("secret"));
    let invalid = parse_path_field::<String>("%FF").unwrap_err();
    assert_eq!(invalid.code(), Code::InvalidArgument);
    assert!(!invalid.to_string().is_empty());
    let invalid = parse_reserved_path_field::<String>("%FF").unwrap_err();
    assert_eq!(invalid.code(), Code::InvalidArgument);
    assert!(!invalid.to_string().is_empty());
    let invalid = parse_path_enum_value::<i32>("%FF", |_| None).unwrap_err();
    assert_eq!(invalid.code(), Code::InvalidArgument);
    assert!(!invalid.to_string().is_empty());
    let invalid = parse_reserved_path_enum_value::<i32>("%FF", |_| None).unwrap_err();
    assert_eq!(invalid.code(), Code::InvalidArgument);
    assert!(!invalid.to_string().is_empty());
}

#[test]
fn decode_fast_path_source_and_map_access_errors() {
    #[derive(Debug)]
    struct RejectDecode;
    impl<'de> Deserialize<'de> for RejectDecode {
        fn deserialize<D: serde::Deserializer<'de>>(_: D) -> Result<Self, D::Error> {
            Err(serde::de::Error::custom("visitor sentinel"))
        }
    }
    #[derive(Debug)]
    struct ValueBeforeKey;
    impl<'de> Deserialize<'de> for ValueBeforeKey {
        fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            struct Visitor;
            impl<'de> serde::de::Visitor<'de> for Visitor {
                type Value = ValueBeforeKey;
                fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    formatter.write_str("a map")
                }
                fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                    let _: Value = map.next_value()?;
                    Ok(ValueBeforeKey)
                }
            }
            deserializer.deserialize_map(Visitor)
        }
    }
    let error = decode_request::<RejectDecode>(&[], b"", RequestBodyKind::None).unwrap_err();
    assert_eq!(error.code(), Code::InvalidArgument);
    // Intentional implementation-detail check: decoding must retain the injected visitor failure.
    assert!(
        std::iter::successors(Some(&error as &(dyn std::error::Error + 'static)), |error| {
            std::error::Error::source(*error)
        })
        .any(|error| {
            error
                .downcast_ref::<serde::de::value::Error>()
                .is_some_and(|de_error| de_error.to_string().contains("visitor sentinel"))
        })
    );
    assert_eq!(decode_request::<Value>(&[], b"", RequestBodyKind::Whole).unwrap(), json!({}));

    let error = decode_request::<ValueBeforeKey>(&[("x", "1")], b"", RequestBodyKind::None).unwrap_err();
    assert_eq!(error.code(), Code::InvalidArgument);
    assert!(!error.to_string().is_empty());
}

#[cfg(feature = "serving")]
#[test]
fn serving_default_body_limit_is_inclusive() {
    use bytes::Bytes;
    use http_body_util::Full;
    use rest_over_grpc::serving::{DEFAULT_MAX_BODY_BYTES, serve_http_fn};
    for (length, expected) in [
        (DEFAULT_MAX_BODY_BYTES, StatusCode::OK),
        (DEFAULT_MAX_BODY_BYTES + 1, StatusCode::PAYLOAD_TOO_LARGE),
    ] {
        let request = http::Request::new(Full::new(Bytes::from(vec![b'x'; length])));
        let response = block_on(serve_http_fn(request, |_, _, _, body| async move {
            assert_eq!(body.len(), DEFAULT_MAX_BODY_BYTES);
            HttpResponse::ok_json(Vec::new())
        }));
        assert_eq!(response.status(), expected);
    }
}
