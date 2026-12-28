// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! The route fields of the server events.

#![allow(clippy::unwrap_used, reason = "test code")]

use std::future::poll_fn;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::task::Poll;

use data_privacy::RedactionEngine;
use future_assert::FutureTestExt;
use http::{Method, StatusCode};
use http_extensions::{HttpRequest, HttpResponse};
use http_telemetry::{Server, TelemetryLayer};
use layered::{Execute, Layer, Service};
use observed::{Severity, Sink, SinkId, Value};
use routerama::{HttpMethod, RouteTable};
use tick::SimpleClock;

use crate::common::{ABANDONED, COMPLETE, Capture, Captured, DURATION, ERROR, PUBLIC, StopAt, duration, server};

#[routerama::resolver]
#[expect(
    dead_code,
    reason = "the middleware reads the route table of the resolver, not the captured fields"
)]
enum Route<'p> {
    #[route(GET, "/books/{book}")]
    GetBook { book: &'p str },
    #[route(GET, "/books/{book}/reviews/{review}")]
    GetReview { book: &'p str, review: &'p str },
    #[route(PURGE, "/cache/{key}")]
    Purge { key: &'p str },
    #[route(GET, "/files/{path=**}")]
    GetFile { path: &'p str },
    #[route(GET, "/static/**")]
    GetStatic,
    #[route(GET, "/img-{id}.png")]
    GetImage { id: &'p str },
    #[route(GET, "/books/{book}/files/**")]
    GetBookFile { book: &'p str },
    /// A route that `resolver` adds at run time.
    Plugin { name: String },
}

fn resolver() -> impl RouteTable + Send + Sync + 'static {
    Route::builder().add_plugin(HttpMethod::GET, "/plugins/{name}").build().unwrap()
}

fn routed(sink: Sink) -> TelemetryLayer<Server> {
    server(sink).route_resolver(resolver())
}

fn request(method: &str, uri: &'static str) -> HttpRequest {
    let mut request = crate::common::get_to(uri);
    *request.method_mut() = Method::from_bytes(method.as_bytes()).unwrap();
    request
}

#[test]
fn matched_route_event_has_route_and_parameters() {
    let (sink, capture) = crate::common::capture_sink();
    routed(sink)
        .route_parameter_data_classes([("book", PUBLIC), ("chapter", PUBLIC)])
        .layer(crate::common::responding(StatusCode::OK))
        .execute(crate::common::get_to("http://example.com/books/rust%20book/reviews/42?sort=new"))
        .unwrap_ready()
        .unwrap();

    let dimensions = vec![
        ("http.request.method", Value::from("GET")),
        ("url.scheme", Value::from("http")),
        ("network.protocol.name", Value::from("http")),
        ("network.protocol.version", Value::from("1.1")),
        ("server.address", Value::from("example.com")),
        ("server.port", Value::I64(80)),
        ("http.route", Value::from("/books/{book}/reviews/{review}")),
        ("http.response.status_code", Value::I64(200)),
    ];
    let mut logs = dimensions.clone();
    logs.extend([
        ("url.path", Value::from("/books/rust%20book/reviews/42")),
        (DURATION, Value::F64(0.0)),
        ("http.route.parameter.book", Value::from("rust%20book")),
    ]);
    assert_eq!(
        capture.single(),
        Captured {
            name: COMPLETE,
            severity: Some(Severity::Info),
            message: Some("HTTP server request completed".into()),
            logs,
            dimensions,
            measurements: vec![duration(0.0)],
            enrichments: vec![],
        }
    );
}

#[test]
fn http_route_is_template_of_route_that_matches_method_text_and_path() {
    let rows = [
        ("GET", "/books/1", Some("/books/{book}")),
        ("PURGE", "/cache/1", Some("/cache/{key}")),
        ("GET", "/plugins/1", Some("/plugins/{name}")),
        ("GET", "/missing", None),
        ("CONNECT", "example.com:443", None),
    ];
    let route = |method, uri| {
        let capture = Capture::new(|name| name == COMPLETE);
        routed(crate::common::sink_with(&capture))
            .layer(crate::common::responding(StatusCode::OK))
            .execute(request(method, uri))
            .unwrap_ready()
            .unwrap();
        capture.single().log("http.route").cloned()
    };

    assert_eq!(
        rows.map(|(method, uri, _)| route(method, uri)),
        rows.map(|(.., template)| template.map(Value::from))
    );
}

#[test]
fn url_path_redacts_each_route_parameter_else_whole_path() {
    let rows = [
        (
            "/books/rust/reviews/42?sort=new",
            "/books/<test/public:rust>/reviews/<templated_uri/unknown_uri:42>",
        ),
        ("/files/a/b.txt", "/files/<templated_uri/unknown_uri:a/b.txt>"),
        ("/img-cat.png", "/img-<templated_uri/unknown_uri:cat>.png"),
        ("/files", "<templated_uri/unknown_uri:/files>"),
        ("/static/a/b", "<templated_uri/unknown_uri:/static/a/b>"),
        (
            "/books/rust/files/a.txt",
            "/books/<test/public:rust><templated_uri/unknown_uri:/files/a.txt>",
        ),
        ("/missing?sort=new", "<templated_uri/unknown_uri:/missing>"),
    ];
    let url_path = |uri| {
        let capture = Capture::with_engine(|name| name == COMPLETE, crate::common::tagging_engine());
        routed(crate::common::sink_with(&capture))
            .route_parameter_data_classes([("book", PUBLIC)])
            .layer(crate::common::responding(StatusCode::OK))
            .execute(crate::common::get_to(uri))
            .unwrap_ready()
            .unwrap();
        capture.single().log("url.path").cloned()
    };

    assert_eq!(rows.map(|(uri, _)| url_path(uri)), rows.map(|(_, path)| Some(Value::from(path))));
}

#[test]
fn error_and_abandoned_events_have_route_and_parameters() {
    let layer_for = |capture: &Capture| routed(crate::common::sink_with(capture)).route_parameter_data_classes([("book", PUBLIC)]);

    let failed = Capture::new(|name| name == ERROR);
    layer_for(&failed)
        .layer(crate::common::FAILING)
        .execute(crate::common::get_to("/books/1"))
        .unwrap_ready()
        .unwrap_err();
    let panicked = Capture::new(|name| name == ERROR);
    let panicking =
        Execute::new(|_: HttpRequest| poll_fn(|_| -> Poll<http_extensions::Result<HttpResponse>> { panic!("the handler panicked") }));
    let service = layer_for(&panicked).layer(panicking);
    catch_unwind(AssertUnwindSafe(|| {
        service.execute(crate::common::get_to("/books/1")).unwrap_ready()
    }))
    .unwrap_err();
    let abandoned = Capture::new(|name| name == ABANDONED);
    drop(
        layer_for(&abandoned)
            .layer(crate::common::NeverResponding)
            .execute(crate::common::get_to("/books/1")),
    );

    let route = |capture: Capture| {
        let event = capture.single();
        (
            event.name,
            ["http.route", "http.route.parameter.book"].map(|key| event.log(key).cloned()),
        )
    };
    let fields = [Some(Value::from("/books/{book}")), Some(Value::from("1"))];
    assert_eq!(
        [failed, panicked, abandoned].map(route),
        [(ERROR, fields.clone()), (ERROR, fields.clone()), (ABANDONED, fields)]
    );
}

#[test]
fn each_processor_redacts_parameter_with_its_own_redactor() {
    let printing = Capture::new(|name| name == COMPLETE);
    let erasing = Capture::with_engine(|name| name == COMPLETE, RedactionEngine::default());
    let sink = Sink::builder(SinkId::new("two"))
        .clock(SimpleClock::new_frozen())
        .processors(vec![Arc::new(printing.clone()), Arc::new(erasing.clone())])
        .build();

    routed(sink)
        .route_parameter_data_classes([("book", PUBLIC)])
        .layer(crate::common::responding(StatusCode::OK))
        .execute(crate::common::get_to("/books/rust"))
        .unwrap_ready()
        .unwrap();

    assert_eq!(
        [printing, erasing].map(|capture| capture.single().log("http.route.parameter.book").cloned()),
        [Some(Value::from("rust")), Some(Value::from(""))]
    );
}

#[test]
fn parameters_configured_before_resolver_are_logged() {
    let (sink, capture) = crate::common::capture_sink();
    server(sink)
        .route_parameter_data_classes([("book", PUBLIC)])
        .route_resolver(resolver())
        .layer(crate::common::responding(StatusCode::OK))
        .execute(crate::common::get_to("/books/1"))
        .unwrap_ready()
        .unwrap();

    assert_eq!(capture.single().log("http.route.parameter.book").cloned(), Some(Value::from("1")));
}

#[test]
fn processor_that_stops_at_url_path_or_parameter_visits_no_later_field() {
    let after_stop = |prefix| {
        let stop = StopAt::new(prefix);
        routed(crate::common::stop_sink(&stop))
            .route_parameter_data_classes([("book", PUBLIC), ("review", PUBLIC)])
            .layer(crate::common::responding(StatusCode::OK))
            .execute(crate::common::get_to("/books/rust/reviews/42"))
            .unwrap_ready()
            .unwrap();
        stop.after_stop()
    };

    assert_eq!(["url.path", "http.route.parameter."].map(after_stop), [Some(vec![]), Some(vec![])]);
}
