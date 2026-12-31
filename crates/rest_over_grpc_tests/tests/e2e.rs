// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! End-to-end transcoding tests: real `pbjson` messages flowing through the
//! generated REST router, service trait, and transcoder.

use futures::StreamExt as _;
use futures::executor::block_on;
use http::{HeaderMap, HeaderValue};
use rest_over_grpc::transcoding::{HttpResponse, Transcode, TranscodeResponse};
use rest_over_grpc_tests::custom::{InMemoryLibrary, Transcoder};
use serde_json::Value;

/// Unwraps a unary [`TranscodeResponse`] into its buffered [`HttpResponse`].
fn unary(response: TranscodeResponse) -> HttpResponse {
    match response {
        TranscodeResponse::Unary(http) => Some(http),
        TranscodeResponse::Streaming(_) => None,
    }
    .expect("expected a unary response")
}

/// Collects a streaming [`TranscodeResponse`]'s frames, returning its content
/// type and concatenated body bytes.
async fn streaming(response: TranscodeResponse) -> (String, Vec<u8>) {
    let stream = match response {
        TranscodeResponse::Streaming(stream) => Some(stream),
        TranscodeResponse::Unary(_) => None,
    }
    .expect("expected a streaming response");
    let content_type = stream.content_type().to_str().expect("generated content type is ASCII").to_owned();
    let frames: Vec<Vec<u8>> = stream.into_frames().map(|frame| frame.expect("frame")).collect().await;
    (content_type, frames.concat())
}

fn body(value: &HttpResponse) -> Value {
    serde_json::from_slice(value.body()).expect("response body is valid JSON")
}

/// Builds a request header map carrying a single `Accept` value.
fn accept(value: &'static str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    _ = headers.insert("accept", HeaderValue::from_static(value));
    headers
}

#[test]
fn get_shelf_binds_path_variable() {
    block_on(async {
        let resp = unary(
            Transcoder::new(InMemoryLibrary)
                .transcode("GET", "/v1/shelves/history", HeaderMap::new(), b"")
                .await,
        );
        assert_eq!(resp.status().as_u16(), 200);
        let json = body(&resp);
        assert_eq!(json["name"], "shelves/history");
        assert_eq!(json["theme"], "history");
    });
}

#[test]
fn create_shelf_binds_body_field() {
    block_on(async {
        let payload = br#"{"name":"ignored","theme":"sci-fi"}"#;
        let resp = unary(
            Transcoder::new(InMemoryLibrary)
                .transcode("POST", "/v1/shelves", HeaderMap::new(), payload)
                .await,
        );
        assert_eq!(resp.status().as_u16(), 200);
        let json = body(&resp);
        assert_eq!(json["name"], "shelves/created");
        assert_eq!(json["theme"], "sci-fi");
    });
}

#[test]
fn list_shelves_binds_query_parameter() {
    block_on(async {
        let resp = unary(
            Transcoder::new(InMemoryLibrary)
                .transcode("GET", "/v1/shelves?filter=science", HeaderMap::new(), b"")
                .await,
        );
        assert_eq!(resp.status().as_u16(), 200);
        let json = body(&resp);
        let shelves = json["shelves"].as_array().expect("array");
        assert_eq!(shelves.len(), 1);
        assert_eq!(shelves[0]["theme"], "science");
    });
}

#[test]
fn list_shelves_by_genre_binds_enum_path_variable_by_name() {
    block_on(async {
        let resp = unary(
            Transcoder::new(InMemoryLibrary)
                .transcode("GET", "/v1/shelves/genre/SCIENCE", HeaderMap::new(), b"")
                .await,
        );
        assert_eq!(resp.status().as_u16(), 200);
        let json = body(&resp);
        let shelves = json["shelves"].as_array().expect("array");
        assert_eq!(shelves.len(), 1);
        assert_eq!(shelves[0]["theme"], "science");
    });
}

#[test]
fn list_shelves_by_genre_binds_enum_path_variable_by_number() {
    block_on(async {
        let resp = unary(
            Transcoder::new(InMemoryLibrary)
                .transcode("GET", "/v1/shelves/genre/1", HeaderMap::new(), b"")
                .await,
        );
        assert_eq!(resp.status().as_u16(), 200);
        let json = body(&resp);
        let shelves = json["shelves"].as_array().expect("array");
        assert_eq!(shelves.len(), 1);
        assert_eq!(shelves[0]["theme"], "history");
    });
}

#[test]
fn list_shelves_by_genre_rejects_an_unknown_enum_value() {
    block_on(async {
        let resp = unary(
            Transcoder::new(InMemoryLibrary)
                .transcode("GET", "/v1/shelves/genre/BOGUS", HeaderMap::new(), b"")
                .await,
        );
        assert_eq!(resp.status().as_u16(), 400);
    });
}

#[test]
fn stream_shelves_renders_json_array() {
    block_on(async {
        let (content_type, bytes) = streaming(
            Transcoder::new(InMemoryLibrary)
                .transcode("GET", "/v1/shelves:stream", HeaderMap::new(), b"")
                .await,
        )
        .await;
        assert_eq!(content_type, "application/json");
        let json: Value = serde_json::from_slice(&bytes).expect("streamed JSON array");
        let shelves = json.as_array().expect("streamed JSON array");
        assert_eq!(shelves.len(), 2);
        assert_eq!(shelves[0]["name"], "shelves/1");
    });
}

#[test]
fn stream_shelves_filters_via_query() {
    block_on(async {
        let (_content_type, bytes) = streaming(
            Transcoder::new(InMemoryLibrary)
                .transcode("GET", "/v1/shelves:stream?filter=science", HeaderMap::new(), b"")
                .await,
        )
        .await;
        let json: Value = serde_json::from_slice(&bytes).expect("streamed JSON array");
        let shelves = json.as_array().expect("streamed JSON array");
        assert_eq!(shelves.len(), 1);
        assert_eq!(shelves[0]["theme"], "science");
    });
}

#[test]
fn stream_shelves_negotiates_encoding_via_accept() {
    block_on(async {
        let (ndjson_type, ndjson_bytes) = streaming(
            Transcoder::new(InMemoryLibrary)
                .transcode("GET", "/v1/shelves:stream", accept("application/x-ndjson"), b"")
                .await,
        )
        .await;
        assert_eq!(ndjson_type, "application/x-ndjson");
        let line_count = ndjson_bytes.split(|&b| b == b'\n').filter(|l| !l.is_empty()).count();
        assert_eq!(line_count, 2);

        let (sse_type, sse_bytes) = streaming(
            Transcoder::new(InMemoryLibrary)
                .transcode("GET", "/v1/shelves:stream", accept("text/event-stream"), b"")
                .await,
        )
        .await;
        assert_eq!(sse_type, "text/event-stream");
        assert!(std::str::from_utf8(&sse_bytes).expect("utf8").starts_with("data: "));
    });
}

#[test]
fn typed_query_fields_flow_through_generated_pbjson_messages() {
    block_on(async {
        let target = concat!(
            "/v1/shelves:search?",
            "include_archived=true&tags=first&tags=second&genre=2&threshold=1.5&",
            "options%2Eenabled=true&numeric_text=2"
        );
        let resp = unary(
            Transcoder::new(InMemoryLibrary)
                .transcode("GET", target, HeaderMap::new(), b"")
                .await,
        );
        assert_eq!(resp.status().as_u16(), 200, "{}", String::from_utf8_lossy(resp.body()));
        let json = body(&resp);
        assert_eq!(json["includeArchived"], true);
        assert_eq!(json["tags"], serde_json::json!(["first", "second"]));
        assert_eq!(json["genre"], "SCIENCE");
        assert_eq!(json["threshold"], 1.5);
        assert_eq!(json["options"]["enabled"], true);
        assert_eq!(json["numericText"], "2");
    });
}

#[test]
fn enum_names_that_look_like_floats_are_field_specific() {
    block_on(async {
        let transcoder = Transcoder::new(InMemoryLibrary);
        for (raw, name) in [("INF", "INF"), ("%4eAN", "NAN"), ("3", "INF"), ("4", "NAN")] {
            let target = format!("/v1/shelves:search?g%65nre={raw}&threshold=1.5");
            let response = unary(transcoder.transcode("GET", &target, HeaderMap::new(), b"").await);
            assert_eq!(response.status(), 200);
            assert_eq!(
                serde_json::from_slice::<Value>(response.body()).unwrap(),
                serde_json::json!({"genre":name,"threshold":1.5})
            );
        }
    });
}

#[test]
fn enum_lookup_consumes_one_literal_key_for_each_map() {
    block_on(async {
        let target = concat!(
            "/v1/shelves:search?genres.bookId=INF&genres.book_id=NAN&",
            "entries.first.genre=INF&entries.other+key.genre=NAN&entries.first.enabled=true"
        );
        let response = unary(
            Transcoder::new(InMemoryLibrary)
                .transcode("GET", target, HeaderMap::new(), b"")
                .await,
        );
        assert_eq!(response.status(), 200, "{}", String::from_utf8_lossy(response.body()));
        assert_eq!(
            body(&response),
            serde_json::json!({
                "genres": {"bookId":"INF", "book_id":"NAN"},
                "entries": {"first":{"genre":"INF","enabled":true}, "other key":{"genre":"NAN"}}
            })
        );
    });
}

#[test]
fn malformed_query_encoding_and_noncanonical_float_are_rejected() {
    block_on(async {
        for target in [
            "/v1/shelves:search?numeric_text=%FF",
            "/v1/shelves:search?numeric%zztext=x",
            "/v1/shelves:search?genre=inf",
            "/v1/shelves:search?genre=NaN",
            "/v1/shelves:search?threshold=inf",
            "/v1/shelves:search?threshold=INF",
            "/v1/shelves:search?threshold=NAN",
            "/v1/shelves:search?include_archived=true&include_archived=false",
        ] {
            let resp = unary(
                Transcoder::new(InMemoryLibrary)
                    .transcode("GET", target, HeaderMap::new(), b"")
                    .await,
            );
            assert_eq!(resp.status().as_u16(), 400, "{target}");
        }
    });
}

#[test]
fn additional_binding_uses_its_own_body_and_response_body() {
    block_on(async {
        let primary = unary(
            Transcoder::new(InMemoryLibrary)
                .transcode("PATCH", "/v1/shelves/primary", HeaderMap::new(), br#"{"theme":"history"}"#)
                .await,
        );
        assert_eq!(body(&primary), serde_json::json!({"name":"shelves/primary","theme":"history"}));

        let additional = unary(
            Transcoder::new(InMemoryLibrary)
                .transcode(
                    "POST",
                    "/v1/shelves/secondary:replace",
                    HeaderMap::new(),
                    br#"{"shelf":{"theme":"science"},"force":true}"#,
                )
                .await,
        );
        assert_eq!(body(&additional), serde_json::json!(1));
    });
}

#[test]
fn response_body_field_at_its_default_serializes_the_default() {
    block_on(async {
        // `force:false` makes the handler return `result_code = 0`. pbjson omits
        // default-valued fields, so selecting `result_code` as the response body used
        // to fail with a 500; it must now serialize the proto3 default `0`.
        let response = unary(
            Transcoder::new(InMemoryLibrary)
                .transcode(
                    "POST",
                    "/v1/shelves/secondary:replace",
                    HeaderMap::new(),
                    br#"{"shelf":{"theme":"science"},"force":false}"#,
                )
                .await,
        );
        assert_eq!(response.status().as_u16(), 200);
        assert_eq!(body(&response), serde_json::json!(0));
    });
}

#[test]
fn a_duplicate_body_key_is_rejected_on_the_query_overlay_path() {
    block_on(async {
        // A present query forces the body through the overlay decoder rather than the
        // direct fast path; a duplicate field in the body must still be rejected.
        let response = unary(
            Transcoder::new(InMemoryLibrary)
                .transcode(
                    "POST",
                    "/v1/shelves/secondary:replace?force=true",
                    HeaderMap::new(),
                    br#"{"shelf":{"theme":"science"},"force":true,"force":false}"#,
                )
                .await,
        );
        assert_eq!(response.status().as_u16(), 400);
    });
}

#[test]
fn streaming_response_body_selects_each_item_field() {
    block_on(async {
        let (content_type, bytes) = streaming(
            Transcoder::new(InMemoryLibrary)
                .transcode("GET", "/v1/shelfThemes:stream", HeaderMap::new(), b"")
                .await,
        )
        .await;
        assert_eq!(content_type, "application/json");
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).expect("streamed JSON"),
            serde_json::json!(["history", "science"])
        );
    });
}

#[test]
fn multi_segment_capture_preserves_encoded_slash_and_rejects_bad_encoding() {
    block_on(async {
        let resp = unary(
            Transcoder::new(InMemoryLibrary)
                .transcode("GET", "/v1/tree/a%2Fb%20c", HeaderMap::new(), b"")
                .await,
        );
        assert_eq!(resp.status().as_u16(), 200);
        assert_eq!(body(&resp)["path"], "a%2Fb c");

        for target in ["/v1/tree/%FF", "/v1/tree/%zz"] {
            let resp = unary(
                Transcoder::new(InMemoryLibrary)
                    .transcode("GET", target, HeaderMap::new(), b"")
                    .await,
            );
            assert_eq!(resp.status().as_u16(), 400, "{target}");
        }
    });
}

#[test]
fn streaming_accept_quality_excludes_zero_quality_encoding() {
    block_on(async {
        let (content_type, _) = streaming(
            Transcoder::new(InMemoryLibrary)
                .transcode(
                    "GET",
                    "/v1/shelves:stream",
                    accept("text/event-stream;q=0, application/x-ndjson;q=0.5"),
                    b"",
                )
                .await,
        )
        .await;
        assert_eq!(content_type, "application/x-ndjson");
    });
}

#[test]
fn unknown_route_yields_404() {
    block_on(async {
        let resp = unary(
            Transcoder::new(InMemoryLibrary)
                .transcode("GET", "/v1/widgets/1", HeaderMap::new(), b"")
                .await,
        );
        assert_eq!(resp.status().as_u16(), 404);
    });
}

#[test]
fn try_transcode_distinguishes_unmatched_routes() {
    block_on(async {
        assert!(
            Transcoder::new(InMemoryLibrary)
                .try_transcode("GET", "/v1/widgets/1", HeaderMap::new(), b"")
                .await
                .is_none()
        );
        let matched = Transcoder::new(InMemoryLibrary)
            .try_transcode("GET", "/v1/shelves/history", HeaderMap::new(), b"")
            .await;
        assert_eq!(unary(matched.expect("route matched")).status().as_u16(), 200);
        let missing = Transcoder::new(InMemoryLibrary)
            .try_transcode("GET", "/v1/shelves/missing", HeaderMap::new(), b"")
            .await;
        assert_eq!(unary(missing.expect("route matched")).status().as_u16(), 404);
    });
}

#[test]
fn handler_status_maps_to_http() {
    block_on(async {
        let resp = unary(
            Transcoder::new(InMemoryLibrary)
                .transcode("GET", "/v1/shelves/missing", HeaderMap::new(), b"")
                .await,
        );
        assert_eq!(resp.status().as_u16(), 404);
        let json = body(&resp);
        assert_eq!(json["message"], "no such shelf");
    });
}

#[test]
fn method_disambiguates_same_path() {
    block_on(async {
        let get = unary(
            Transcoder::new(InMemoryLibrary)
                .transcode("GET", "/v1/shelves", HeaderMap::new(), b"")
                .await,
        );
        assert!(body(&get)["shelves"].is_array());

        let payload = br#"{"theme":"poetry"}"#;
        let post = unary(
            Transcoder::new(InMemoryLibrary)
                .transcode("POST", "/v1/shelves", HeaderMap::new(), payload)
                .await,
        );
        assert_eq!(body(&post)["theme"], "poetry");
    });
}

#[test]
fn handler_sets_response_headers_and_echoes_request_metadata() {
    block_on(async {
        let mut request = HeaderMap::new();
        _ = request.insert("x-trace-id", HeaderValue::from_static("trace-42"));

        let resp = unary(
            Transcoder::new(InMemoryLibrary)
                .transcode("GET", "/v1/shelves/history", request, b"")
                .await,
        );
        assert_eq!(resp.status().as_u16(), 200);
        assert_eq!(resp.headers()["etag"], "\"shelf-v1\"");
        assert_eq!(resp.headers()["x-trace-id"], "trace-42");
        assert_eq!(resp.content_type(), "application/json");
    });
}

#[test]
fn create_sets_location_header() {
    block_on(async {
        let payload = br#"{"theme":"sci-fi"}"#;
        let resp = unary(
            Transcoder::new(InMemoryLibrary)
                .transcode("POST", "/v1/shelves", HeaderMap::new(), payload)
                .await,
        );
        assert_eq!(resp.status().as_u16(), 200);
        assert_eq!(resp.headers()["location"], "/v1/shelves/created");
    });
}

#[test]
fn error_status_carries_details() {
    block_on(async {
        let resp = unary(
            Transcoder::new(InMemoryLibrary)
                .transcode("GET", "/v1/shelves/missing", HeaderMap::new(), b"")
                .await,
        );
        assert_eq!(resp.status().as_u16(), 404);
        let json = body(&resp);
        assert_eq!(json["message"], "no such shelf");
        let details = json["details"].as_array().expect("details array");
        assert_eq!(details.len(), 1);
        assert_eq!(details[0]["resourceName"], "shelves/missing");
    });
}
