// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! `url.scheme`, `server.address` and `server.port` of the server events, and the requests that
//! `excluded_paths` leaves out.

#![allow(clippy::unwrap_used, reason = "test code")]

mod common;

use std::task::Poll;

use common::{ACTIVE, COMPLETE, Capture, Echoing, Step, data, poll_frame, scripted, server, with_scheme_sources};
use future_assert::FutureTestExt;
use http::header::HOST;
use http::{HeaderValue, StatusCode};
use http_extensions::{ConnectionScheme, HttpRequest};
use http_headers::source::MAX_CUSTOM_LIST_ITEMS;
use http_telemetry::{Server, TelemetryLayer};
use layered::{Layer, Service};
use observed::Value;
use templated_uri::BasePath;

/// A `GET` request to `uri`, with the `Host` header `host` if it is `Some`.
fn get(uri: &'static str, host: Option<&'static str>) -> HttpRequest {
    let mut request = common::get_to(uri);
    if let Some(host) = host {
        request.headers_mut().insert(HOST, HeaderValue::from_static(host));
    }
    request
}

/// The fields `keys` of the complete event of `request`, each as a log field and as a metric
/// dimension.
fn server_fields<const N: usize>(request: HttpRequest, keys: [&str; N]) -> [(Option<Value>, Option<Value>); N] {
    let capture = Capture::new(|name| name == COMPLETE);
    server(common::sink_with(&capture))
        .layer(common::responding(StatusCode::OK))
        .execute(request)
        .unwrap_ready()
        .unwrap();
    let event = capture.single();
    keys.map(|key| (event.log(key).cloned(), event.dimension(key).cloned()))
}

/// `scheme` as the log field and the metric dimension `url.scheme`, or neither if it is `None`.
fn logged_and_metered(scheme: Option<&'static str>) -> [(Option<Value>, Option<Value>); 1] {
    let value = scheme.map(Value::from);
    [(value.clone(), value)]
}

/// The names of the events that the server layer that `configure` sets up emits for a request to
/// `uri`.
fn event_names(configure: impl FnOnce(TelemetryLayer<Server>) -> TelemetryLayer<Server>, uri: &'static str) -> Vec<&'static str> {
    let capture = Capture::new(|_| true);
    configure(server(common::sink_with(&capture)))
        .layer(common::responding(StatusCode::OK))
        .execute(get(uri, None))
        .unwrap_ready()
        .unwrap();
    capture.names()
}

#[test]
fn server_address_and_port_come_from_uri_authority_else_host_header() {
    let rows = [
        ("http://example.com:8080/", Some("other:9090"), "example.com", 8080),
        ("https://example.com/", Some("other:9090"), "example.com", 443),
        ("http://example.com/", None, "example.com", 80),
        ("/", Some("example.com:8080"), "example.com", 8080),
    ];
    let fields = |address: &'static str, port: i64| {
        let (address, port) = (Some(Value::from(address)), Some(Value::I64(port)));
        [(address.clone(), address), (port.clone(), port)]
    };

    assert_eq!(
        rows.map(|(uri, host, ..)| server_fields(get(uri, host), ["server.address", "server.port"])),
        rows.map(|(.., address, port)| fields(address, port))
    );
}

#[test]
fn url_scheme_comes_from_forwarding_headers_else_uri_else_connection() {
    let rows = [
        ("/books/1", None, None, None, None),
        ("/books/1", None, None, Some(ConnectionScheme::Http), Some("http")),
        ("/books/1", None, None, Some(ConnectionScheme::Https), Some("https")),
        (
            "http://example.com/books/1",
            None,
            None,
            Some(ConnectionScheme::Https),
            Some("http"),
        ),
        (
            "http://example.com/books/1",
            None,
            Some("https"),
            Some(ConnectionScheme::Http),
            Some("https"),
        ),
        (
            "http://example.com/books/1",
            Some("for=192.0.2.60"),
            Some("https"),
            None,
            Some("https"),
        ),
        ("/books/1", Some("proto=https"), Some("http"), None, Some("https")),
    ];

    assert_eq!(
        rows.map(|(uri, forwarded, x_forwarded_proto, connection, _)| {
            server_fields(with_scheme_sources(uri, forwarded, x_forwarded_proto, connection), ["url.scheme"])
        }),
        rows.map(|(.., scheme)| logged_and_metered(scheme))
    );
}

#[test]
fn forwarded_header_gives_its_first_proto_with_a_value() {
    let rows = [
        ("for=192.0.2.60;proto=https;by=203.0.113.43", Some("https")),
        (";proto=https", Some("https")),
        ("Proto=HTTPS", Some("https")),
        (r#"proto="https""#, Some("https")),
        ("for=192.0.2.43, for=198.51.100.17;proto=https", Some("https")),
        ("proto=https, proto=http", Some("https")),
        ("proto=, proto=https", Some("https")),
        ("proto=wss", Some("_OTHER")),
        ("for=192.0.2.60", None),
        (r#"for="_gazonk;proto=https""#, None),
        (r#"for="192.0.2.60, proto=https"#, None),
    ];

    assert_eq!(
        rows.map(|(forwarded, _)| server_fields(with_scheme_sources("/books/1", Some(forwarded), None, None), ["url.scheme"])),
        rows.map(|(_, scheme)| logged_and_metered(scheme))
    );
}

#[test]
fn forwarded_element_beyond_the_parameter_limit_gives_no_scheme() {
    let forwarded: &'static str = format!("{}proto=https", ";".repeat(MAX_CUSTOM_LIST_ITEMS)).leak();

    assert_eq!(
        server_fields(with_scheme_sources("/books/1", Some(forwarded), None, None), ["url.scheme"]),
        logged_and_metered(None)
    );
}

#[test]
fn x_forwarded_proto_header_gives_its_first_value() {
    let rows = [
        ("HTTP", Some("http")),
        ("https , http", Some("https")),
        (", https", Some("https")),
        ("wss", Some("_OTHER")),
        ("", None),
    ];

    assert_eq!(
        rows.map(|(proto, _)| server_fields(with_scheme_sources("/books/1", None, Some(proto), None), ["url.scheme"])),
        rows.map(|(_, scheme)| logged_and_metered(scheme))
    );
}

#[test]
fn excluded_request_reaches_handler_unchanged_and_emits_no_event() {
    let capture = Capture::new(|_| true);
    let service = server(common::sink_with(&capture))
        .excluded_paths([BasePath::from_static("/health/")])
        .layer(Echoing(StatusCode::ACCEPTED));

    let response = service
        .execute(get("/health/live", None).map(|_| scripted([data("ok"), Step::Pending])))
        .unwrap_ready()
        .unwrap();
    let status = response.status();
    let mut body = response.into_body();
    let Poll::Ready(Some(Ok(frame))) = poll_frame(&mut body) else {
        panic!("the body of the handler must return its first frame");
    };
    // A wrapped body that is dropped before its end would emit the abandoned event.
    drop(body);

    assert_eq!(
        (status, frame.into_data().unwrap().to_vec(), capture.names()),
        (StatusCode::ACCEPTED, b"ok".to_vec(), vec![])
    );
}

#[test]
fn excluded_paths_match_raw_path_and_subpaths_ignoring_ascii_case() {
    let rows: [(&[&'static str], &'static str, bool); 11] = [
        (&["/health/"], "/health", true),
        (&["/health/"], "/HEALTH/live", true),
        (&["/Health/"], "/health?probe=1", true),
        (&["/metrics/", "/health/"], "/health", true),
        (&["/"], "/books/1", true),
        (&["/health/"], "/healths", false),
        (&["/health/"], "/status/live", false),
        (&["/health/"], "/api/health", false),
        (&["/health/"], "/%68ealth", false),
        (&["/health/"], "/hea", false),
        (&["/health/"], "/status", false),
    ];
    let excluded = |paths: &[&'static str], uri| {
        let configure = |layer: TelemetryLayer<Server>| layer.excluded_paths(paths.iter().map(|path| BasePath::from_static(path)));
        event_names(configure, uri).is_empty()
    };

    assert_eq!(
        rows.map(|(paths, uri, _)| excluded(paths, uri)),
        rows.map(|(.., excluded)| excluded)
    );
}

#[test]
fn excluded_paths_replace_earlier_paths() {
    let configure = |layer: TelemetryLayer<Server>| {
        layer
            .excluded_paths([BasePath::from_static("/health/")])
            .excluded_paths([BasePath::from_static("/metrics/")])
    };

    assert_eq!(event_names(configure, "/health"), vec![ACTIVE, COMPLETE, ACTIVE]);
}
