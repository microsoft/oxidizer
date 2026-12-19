// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! The overhead that the server middleware adds to one request.
//!
//! Each stack gets one request before the measurement. At the first request of a sink on a thread,
//! `observed` allocates storage for that thread. The allocation count of `metabench` covers only
//! the first call of a case, so without that request it also counts this storage.

#[path = "../tests/common/mod.rs"]
mod common;

use std::borrow::Borrow;
use std::hint::black_box;
use std::io::{self, ErrorKind};
use std::sync::Arc;

use common::{
    ACTIVE, Echoing, Failing, NeverResponding, PUBLIC, REQUEST_ID, ReadAll, Responding, SECRET, Step, Tenant, abandon, filled, frames_32,
    in_memory, interested_sink, invalid_utf8, json, post, read_to_end, reading_sink, send, stalled, streamed_bytes, typed, with_headers,
};
use criterion::{BatchSize, BenchmarkId, Criterion};
use data_privacy::{DataClass, RedactionEngine};
use http::header::RETRY_AFTER;
use http::{HeaderValue, Method, Request, StatusCode, Version};
use http_extensions::{HttpBodyBuilder, HttpError, HttpRequest, HttpResponse, RequestHandler};
use http_telemetry::Telemetry;
use layered::Layer;
use observed::context::Transfer;
use observed::{Sink, SinkId};
use routerama::HttpMethod;
use templated_uri::BasePath;
use tick::SimpleClock;

const GROUP: &str = "http_telemetry_server/request";
const CASE: &str = "get";

/// A `Forwarded` header with `proto` between other parameters, as a gateway sends it.
const FORWARDED_VALUE: &str = "for=192.0.2.60;proto=https;by=203.0.113.43";

/// A sink with one processor that reads every field of each event whose name `interested`
/// accepts.
fn filtered_sink(interested: fn(&str) -> bool) -> Sink {
    Sink::builder(SinkId::new("filtered"))
        .clock(SimpleClock::new_frozen())
        .processors(vec![Arc::new(ReadAll {
            engine: RedactionEngine::default(),
            interested,
            reads: |_| true,
        })])
        .build()
}

/// The server middleware over `sink`, in front of [`Responding`]. The stack already got one
/// request.
fn responding_stack(sink: Sink) -> Telemetry<Responding> {
    let stack = Telemetry::server(sink).layer(common::responding(StatusCode::OK));
    drop(send(&stack, common::get()));
    stack
}

/// The server middleware over `sink`, in front of [`NeverResponding`]. The stack already got
/// one request.
fn never_responding_stack(sink: Sink) -> Telemetry<NeverResponding> {
    let stack = Telemetry::server(sink).layer(NeverResponding);
    abandon(&stack, common::get());
    stack
}

/// The server middleware in front of `handler`, over a sink with two processors that read every
/// field, so the allocation count shows that the error event builds `error.type` once. The stack
/// already got one request.
fn failing_stack(handler: Failing) -> Telemetry<Failing> {
    let stack = Telemetry::server(reading_sink(2)).layer(handler);
    drop(send(&stack, common::get()));
    stack
}

/// The server middleware over `sink`, in front of [`Echoing`]. The stack already got one request.
fn echoing_stack(sink: Sink) -> Telemetry<Echoing> {
    let stack = Telemetry::server(sink).layer(Echoing(StatusCode::OK));
    drop(send(&stack, common::get()));
    stack
}

/// The server middleware with the excluded path `/books/`, over a sink with one processor
/// that reads every field, in front of [`Responding`]. The stack already got one request.
fn excluded_stack() -> Telemetry<Responding> {
    let stack = Telemetry::server(reading_sink(1))
        .excluded_paths([BasePath::from_static("/books/")])
        .layer(common::responding(StatusCode::OK));
    drop(send(&stack, common::get()));
    stack
}

/// A `GET` request over HTTP/1.1 whose body takes `steps`. [`Echoing`] responds with this body,
/// so the benchmark builds the response body before the measurement.
fn streamed(steps: impl IntoIterator<Item = Step>) -> HttpRequest {
    common::get().map(|_| common::scripted(steps))
}

/// A `HEAD` request over HTTP/1.1 whose body has bytes. [`Echoing`] responds with this body, and a response to `HEAD`
/// has no content.
fn head_with_body() -> HttpRequest {
    common::request(Method::HEAD, Version::HTTP_11).map(|_| common::scripted([common::data("chunk"), Step::End]))
}

/// Sends `request` to `handler`, polls the response body `polls` times, and drops it.
fn read_body(handler: &impl RequestHandler, request: HttpRequest, polls: usize) {
    let mut body = send(handler, request).expect("the handler responds").into_body();
    for _ in 0..polls {
        drop(black_box(common::poll_frame(&mut body)));
    }
}

/// The server middleware in front of [`Responding`], over a sink that combines three sinks, and
/// an enrichment for that sink. The stack already got one request.
fn enriched_stack() -> (Telemetry<Responding>, Transfer) {
    let sink = Sink::composite([reading_sink(1), reading_sink(1), reading_sink(1)]);
    let enrichment = sink.transfer_context().with_enrichment(Tenant { tenant: "contoso" });
    (responding_stack(sink), enrichment)
}

/// The routes of the resolver that the routed stacks use.
#[routerama::resolver]
#[expect(
    dead_code,
    reason = "the middleware reads the route table of the resolver, not the captured fields"
)]
enum Route<'p> {
    #[route(GET, "/books")]
    ListBooks,
    #[route(GET, "/books/{book}")]
    GetBook { book: &'p str },
    #[route(GET, "/shelves/{shelf}/books/{book}/chapters/{chapter}/pages/{page}/lines/{line}")]
    GetLine {
        shelf: &'p str,
        book: &'p str,
        chapter: &'p str,
        page: &'p str,
        line: &'p str,
    },
}

/// The server middleware with a resolver for [`Route`], over a sink with two processors that read
/// every field, in front of [`Responding`]. If `class` is set, it is the data class of the route
/// parameter `book`. The stack already got `warm_up`, so that the redaction buffer of `observed`
/// on this thread can hold each value of a request like it.
fn routed_stack(class: Option<DataClass>, warm_up: HttpRequest) -> Telemetry<Responding> {
    let mut layer = Telemetry::server(reading_sink(2)).route_resolver(Route::resolver());
    if let Some(class) = class {
        layer = layer.route_parameter_data_classes([("book", class)]);
    }
    let stack = layer.layer(common::responding(StatusCode::OK));
    drop(send(&stack, warm_up));
    stack
}

/// The route of the resolver of [`runtime_routed_stack`], which adds it at run time.
#[routerama::resolver]
enum RuntimeRoute {
    ListBooks,
}

/// The server middleware with a resolver that adds the route `GET /books` at run time, over a sink with two
/// processors that read every field, in front of [`Responding`]. The stack already got one request to that route.
fn runtime_routed_stack() -> Telemetry<Responding> {
    let resolver = RuntimeRoute::builder()
        .add_list_books(HttpMethod::GET, "/books")
        .build()
        .expect("the route is valid");
    let stack = Telemetry::server(reading_sink(2))
        .route_resolver(resolver)
        .layer(common::responding(StatusCode::OK));
    drop(send(&stack, common::get_to("http://example.com/books")));
    stack
}

/// The server middleware with the request header `x-request-id` and the response header
/// `retry-after`, both with `class`, over a sink with two processors that read every field, in
/// front of [`Echoing`]. The stack already got `warm_up`, as for [`routed_stack`].
fn header_stack(class: DataClass, warm_up: HttpRequest) -> Telemetry<Echoing> {
    let stack = Telemetry::server(reading_sink(2))
        .request_header_data_classes([(REQUEST_ID, class.clone())])
        .response_header_data_classes([(RETRY_AFTER, class)])
        .layer(Echoing(StatusCode::OK));
    drop(send(&stack, warm_up));
    stack
}

/// A request for `/books/{book}` whose `book` is longer than 128 bytes. `Sensitive` writes such a
/// value into a `String` before its redactor reads it.
fn long_book() -> HttpRequest {
    Request::get(format!("http://example.com/books/1{}", "0".repeat(128)))
        .body(HttpBodyBuilder::new_fake().empty())
        .expect("the URI is valid")
}

/// A request for a route with five parameters. `routerama` keeps up to four parameter values without an allocation.
fn five_parameters() -> HttpRequest {
    common::get_to("http://example.com/shelves/1/books/1/chapters/1/pages/1/lines/1")
}

/// The request of [`with_headers`] with three lines of `x-request-id`, so the request side of the event has three
/// header values.
fn three_request_ids() -> HttpRequest {
    let mut request = with_headers(HeaderValue::from_static("120"));
    request.headers_mut().append(REQUEST_ID, HeaderValue::from_static("8"));
    request.headers_mut().append(REQUEST_ID, HeaderValue::from_static("9"));
    request
}

/// The server middleware that logs the bodies of `application/json` responses, over a sink with two
/// processors that read every field, in front of [`Echoing`]. The stack already got two such
/// responses, one in memory and one streamed in several frames.
fn response_logging_stack() -> Telemetry<Echoing> {
    let stack = Telemetry::server(reading_sink(2))
        .log_response_bodies(["application/json"], PUBLIC)
        .expect("application/json is a media type")
        .layer(Echoing(StatusCode::OK));
    read_to_end(&stack, json(in_memory(b"{}")));
    read_to_end(&stack, json(streamed_bytes(65536)));
    stack
}

/// The server middleware that logs the bodies of `application/json` requests, over a sink with two processors that
/// read every field, in front of [`Echoing`]. The stack already got one request.
fn request_logging_stack() -> Telemetry<Echoing> {
    let stack = Telemetry::server(reading_sink(2))
        .log_request_bodies(["application/json"], PUBLIC)
        .expect("application/json is a media type")
        .layer(Echoing(StatusCode::OK));
    read_to_end(&stack, post("application/json", streamed_bytes(1024)));
    stack
}

#[metabench::benchmark(INNER_ONLY, GROUP, "inner_only")]
#[bench::get(Box::new(common::responding(StatusCode::OK)), common::get())]
fn inner_only<S: Borrow<Responding>>(handler: S, request: HttpRequest) -> (Result<HttpResponse, HttpError>, S) {
    (send(handler.borrow(), request), handler)
}

#[metabench::benchmark(UNINTERESTED_SINK, GROUP, "uninterested_sink")]
#[bench::get(Box::new(responding_stack(Sink::noop())), common::get())]
fn uninterested_sink<S: Borrow<Telemetry<Responding>>>(stack: S, request: HttpRequest) -> (Result<HttpResponse, HttpError>, S) {
    (send(stack.borrow(), request), stack)
}

#[metabench::benchmark(COMPLETE_EMPTY_BODY, GROUP, "complete_empty_body")]
#[bench::get(Box::new(responding_stack(reading_sink(1))), common::get())]
fn complete_empty_body<S: Borrow<Telemetry<Responding>>>(stack: S, request: HttpRequest) -> (Result<HttpResponse, HttpError>, S) {
    (send(stack.borrow(), request), stack)
}

#[metabench::benchmark(ABANDONED, GROUP, "abandoned")]
#[bench::get(Box::new(never_responding_stack(reading_sink(1))), common::get())]
fn abandoned<S: Borrow<Telemetry<NeverResponding>>>(stack: S, request: HttpRequest) -> S {
    abandon(stack.borrow(), request);
    stack
}

#[metabench::benchmark(METHOD_ORIGINAL_READ, GROUP, "method_original_read")]
#[bench::purge(Box::new(responding_stack(reading_sink(2))), common::purge())]
fn method_original_read<S: Borrow<Telemetry<Responding>>>(stack: S, request: HttpRequest) -> (Result<HttpResponse, HttpError>, S) {
    (send(stack.borrow(), request), stack)
}

#[metabench::benchmark(LONG_METHOD, GROUP, "long_method")]
#[bench::long_extension_method(Box::new(responding_stack(interested_sink())), common::long_extension_method())]
fn long_method<S: Borrow<Telemetry<Responding>>>(stack: S, request: HttpRequest) -> (Result<HttpResponse, HttpError>, S) {
    (send(stack.borrow(), request), stack)
}

#[metabench::benchmark(ENRICHED_THREE_SINKS, GROUP, "enriched_three_sinks")]
#[bench::get(Box::new(enriched_stack()), common::get())]
fn enriched_three_sinks<S: Borrow<(Telemetry<Responding>, Transfer)>>(
    setup: S,
    request: HttpRequest,
) -> (Result<HttpResponse, HttpError>, S) {
    let response = {
        let (stack, enrichment) = setup.borrow();
        let _enrichment = enrichment.apply_current_thread();
        send(stack, request)
    };
    (response, setup)
}

#[metabench::benchmark(ACTIVE_REQUESTS_ONLY, GROUP, "active_requests_only")]
#[bench::https(
    Box::new(responding_stack(filtered_sink(|name| name == ACTIVE))),
    common::get_to("https://example.com/books/1")
)]
#[bench::ftp(
    Box::new(responding_stack(filtered_sink(|name| name == ACTIVE))),
    common::get_to("ftp://example.com/books/1")
)]
#[bench::forwarded(
    Box::new(responding_stack(filtered_sink(|name| name == ACTIVE))),
    common::with_scheme_sources("/books/1", Some(FORWARDED_VALUE), None, None)
)]
#[bench::x_forwarded_proto(
    Box::new(responding_stack(filtered_sink(|name| name == ACTIVE))),
    common::with_scheme_sources("/books/1", None, Some("https"), None)
)]
#[bench::purge(Box::new(responding_stack(filtered_sink(|name| name == ACTIVE))), common::purge())]
fn active_requests_only<S: Borrow<Telemetry<Responding>>>(stack: S, request: HttpRequest) -> (Result<HttpResponse, HttpError>, S) {
    (send(stack.borrow(), request), stack)
}

#[metabench::benchmark(REQUEST_EVENTS_ONLY, GROUP, "request_events_only")]
#[bench::get(Box::new(responding_stack(filtered_sink(|name| name != ACTIVE))), common::get())]
fn request_events_only<S: Borrow<Telemetry<Responding>>>(stack: S, request: HttpRequest) -> (Result<HttpResponse, HttpError>, S) {
    (send(stack.borrow(), request), stack)
}

#[metabench::benchmark(COMPLETE_WITH_SERVER_ADDRESS, GROUP, "complete_with_server_address")]
#[bench::get(Box::new(responding_stack(reading_sink(2))), common::get_to("http://example.com/books/1"))]
fn complete_with_server_address<S: Borrow<Telemetry<Responding>>>(stack: S, request: HttpRequest) -> (Result<HttpResponse, HttpError>, S) {
    (send(stack.borrow(), request), stack)
}

#[metabench::benchmark(EXCLUDED_PATH, GROUP, "excluded_path")]
#[bench::get(Box::new(excluded_stack()), common::get())]
fn excluded_path<S: Borrow<Telemetry<Responding>>>(stack: S, request: HttpRequest) -> (Result<HttpResponse, HttpError>, S) {
    (send(stack.borrow(), request), stack)
}

#[metabench::benchmark(COMPLETE_STREAMED_BODY, GROUP, "complete_streamed_body")]
#[bench::get(Box::new(echoing_stack(reading_sink(1))), streamed([common::data("chunk"), Step::End]))]
fn complete_streamed_body<S: Borrow<Telemetry<Echoing>>>(stack: S, request: HttpRequest) -> S {
    read_body(stack.borrow(), request, 2);
    stack
}

#[metabench::benchmark(ABANDONED_BODY, GROUP, "abandoned_body")]
#[bench::get(Box::new(echoing_stack(reading_sink(1))), streamed([common::data("chunk"), Step::Pending]))]
fn abandoned_body<S: Borrow<Telemetry<Echoing>>>(stack: S, request: HttpRequest) -> S {
    read_body(stack.borrow(), request, 1);
    stack
}

#[metabench::benchmark(BODY_ERROR, GROUP, "body_error")]
#[bench::get(
    Box::new(echoing_stack(reading_sink(1))),
    streamed([Step::Error(HttpError::validation("the page is missing"))])
)]
#[bench::connection_refused(
    Box::new(echoing_stack(reading_sink(1))),
    streamed([Step::Error(HttpError::from(io::Error::from(ErrorKind::ConnectionRefused)))])
)]
fn body_error<S: Borrow<Telemetry<Echoing>>>(stack: S, request: HttpRequest) -> S {
    read_body(stack.borrow(), request, 1);
    stack
}

#[metabench::benchmark(COMPLETE_WITHOUT_CONTENT, GROUP, "complete_without_content")]
#[bench::head(Box::new(echoing_stack(reading_sink(1))), head_with_body())]
fn complete_without_content<S: Borrow<Telemetry<Echoing>>>(stack: S, request: HttpRequest) -> S {
    read_body(stack.borrow(), request, 0);
    stack
}

#[metabench::benchmark(COMPLETE_STREAMED_BODY_WITH_SERVER_ADDRESS, GROUP, "complete_streamed_body_with_server_address")]
#[bench::get(
    Box::new(echoing_stack(reading_sink(2))),
    common::get_to("http://example.com/books/1").map(|_| common::scripted([common::data("chunk"), Step::End]))
)]
fn complete_streamed_body_with_server_address<S: Borrow<Telemetry<Echoing>>>(stack: S, request: HttpRequest) -> S {
    read_body(stack.borrow(), request, 2);
    stack
}

#[metabench::benchmark(INNER_ERROR, GROUP, "inner_error")]
#[bench::validation(Box::new(common::FAILING), common::get())]
#[bench::connection_refused(Box::new(common::FAILING_CHAINED), common::get())]
fn inner_error<S: Borrow<Failing>>(handler: S, request: HttpRequest) -> (Result<HttpResponse, HttpError>, S) {
    (send(handler.borrow(), request), handler)
}

#[metabench::benchmark(HANDLER_ERROR, GROUP, "handler_error")]
#[bench::validation(Box::new(failing_stack(common::FAILING)), common::get())]
#[bench::connection_refused(Box::new(failing_stack(common::FAILING_CHAINED)), common::get())]
fn handler_error<S: Borrow<Telemetry<Failing>>>(stack: S, request: HttpRequest) -> (Result<HttpResponse, HttpError>, S) {
    (send(stack.borrow(), request), stack)
}

#[metabench::benchmark(COMPLETE_WITH_ROUTE, GROUP, "complete_with_route")]
#[bench::get(
    Box::new(routed_stack(None, common::get_to("http://example.com/books"))),
    common::get_to("http://example.com/books")
)]
fn complete_with_route<S: Borrow<Telemetry<Responding>>>(stack: S, request: HttpRequest) -> (Result<HttpResponse, HttpError>, S) {
    (send(stack.borrow(), request), stack)
}

#[metabench::benchmark(COMPLETE_WITH_RUNTIME_ROUTE, GROUP, "complete_with_runtime_route")]
#[bench::get(Box::new(runtime_routed_stack()), common::get_to("http://example.com/books"))]
fn complete_with_runtime_route<S: Borrow<Telemetry<Responding>>>(stack: S, request: HttpRequest) -> (Result<HttpResponse, HttpError>, S) {
    (send(stack.borrow(), request), stack)
}

#[metabench::benchmark(COMPLETE_WITH_ROUTE_PARAMETERS, GROUP, "complete_with_route_parameters")]
#[bench::classified(
    Box::new(routed_stack(Some(PUBLIC), common::get_to("http://example.com/books/1"))),
    common::get_to("http://example.com/books/1")
)]
#[bench::classified_long(Box::new(routed_stack(Some(PUBLIC), long_book())), long_book())]
#[bench::classified_five_parameters(Box::new(routed_stack(Some(PUBLIC), five_parameters())), five_parameters())]
#[bench::erased(
    Box::new(routed_stack(Some(SECRET), common::get_to("http://example.com/books/1"))),
    common::get_to("http://example.com/books/1")
)]
#[bench::unclassified(
    Box::new(routed_stack(None, common::get_to("http://example.com/books/1"))),
    common::get_to("http://example.com/books/1")
)]
fn complete_with_route_parameters<S: Borrow<Telemetry<Responding>>>(
    stack: S,
    request: HttpRequest,
) -> (Result<HttpResponse, HttpError>, S) {
    (send(stack.borrow(), request), stack)
}

#[metabench::benchmark(COMPLETE_WITH_HEADERS, GROUP, "complete_with_headers")]
#[bench::classified(
    Box::new(header_stack(PUBLIC, with_headers(HeaderValue::from_static("120")))),
    with_headers(HeaderValue::from_static("120"))
)]
#[bench::erased(
    Box::new(header_stack(SECRET, with_headers(HeaderValue::from_static("120")))),
    with_headers(HeaderValue::from_static("120"))
)]
#[bench::owned_value(
    Box::new(header_stack(SECRET, with_headers(HeaderValue::from_static("120")))),
    with_headers(HeaderValue::from_str("120").expect("120 is a valid header value"))
)]
#[bench::three_values(Box::new(header_stack(SECRET, with_headers(HeaderValue::from_static("120")))), three_request_ids())]
fn complete_with_headers<S: Borrow<Telemetry<Echoing>>>(stack: S, request: HttpRequest) -> (Result<HttpResponse, HttpError>, S) {
    (send(stack.borrow(), request), stack)
}

#[metabench::benchmark(COMPLETE_WITH_RESPONSE_BODY, GROUP, "complete_with_response_body")]
#[bench::logging_off(Box::new(echoing_stack(reading_sink(2))), json(filled(1024)))]
#[bench::not_matching(Box::new(response_logging_stack()), typed("image/png", filled(1024)))]
#[bench::bytes_1024(Box::new(response_logging_stack()), json(filled(1024)))]
#[bench::frames_32(Box::new(response_logging_stack()), json(frames_32()))]
#[bench::invalid_utf8(Box::new(response_logging_stack()), json(in_memory(&invalid_utf8())))]
#[bench::bytes_65536(Box::new(response_logging_stack()), json(filled(65536)))]
#[bench::streamed_1024(Box::new(response_logging_stack()), json(streamed_bytes(1024)))]
#[bench::streamed_65536(Box::new(response_logging_stack()), json(streamed_bytes(65536)))]
fn complete_with_response_body<S: Borrow<Telemetry<Echoing>>>(stack: S, request: HttpRequest) -> S {
    read_to_end(stack.borrow(), request);
    stack
}

#[metabench::benchmark(COMPLETE_WITH_REQUEST_BODY, GROUP, "complete_with_request_body")]
#[bench::logging_off(Box::new(echoing_stack(reading_sink(2))), post("application/json", streamed_bytes(1024)))]
#[bench::not_matching(Box::new(request_logging_stack()), post("image/png", streamed_bytes(1024)))]
#[bench::bytes_1024(Box::new(request_logging_stack()), post("application/json", filled(1024)))]
#[bench::invalid_utf8(Box::new(request_logging_stack()), post("application/json", in_memory(&invalid_utf8())))]
#[bench::streamed_1024(Box::new(request_logging_stack()), post("application/json", streamed_bytes(1024)))]
#[bench::streamed_65536(Box::new(request_logging_stack()), post("application/json", streamed_bytes(65536)))]
#[bench::stalled_1024_of_65536(Box::new(request_logging_stack()), post("application/json", stalled(1024, 65536)))]
fn complete_with_request_body<S: Borrow<Telemetry<Echoing>>>(stack: S, request: HttpRequest) -> S {
    read_to_end(stack.borrow(), request);
    stack
}

#[expect(clippy::too_many_lines, reason = "one registration for each case of the group")]
fn criterion_benchmarks(criterion: &mut Criterion) {
    let mut group = criterion.benchmark_group(GROUP);
    let handler = common::responding(StatusCode::OK);
    group.bench_function(BenchmarkId::new(INNER_ONLY.benchmark_name(), CASE), |bencher| {
        bencher.iter_batched(common::get, |request| inner_only(&handler, request).0, BatchSize::SmallInput);
    });
    let stack = responding_stack(Sink::noop());
    group.bench_function(BenchmarkId::new(UNINTERESTED_SINK.benchmark_name(), CASE), |bencher| {
        bencher.iter_batched(common::get, |request| uninterested_sink(&stack, request).0, BatchSize::SmallInput);
    });
    let stack = responding_stack(reading_sink(1));
    group.bench_function(BenchmarkId::new(COMPLETE_EMPTY_BODY.benchmark_name(), CASE), |bencher| {
        bencher.iter_batched(common::get, |request| complete_empty_body(&stack, request).0, BatchSize::SmallInput);
    });
    let stack = never_responding_stack(reading_sink(1));
    group.bench_function(BenchmarkId::new(ABANDONED.benchmark_name(), CASE), |bencher| {
        bencher.iter_batched(common::get, |request| abandoned(&stack, request), BatchSize::SmallInput);
    });
    let stack = responding_stack(reading_sink(2));
    group.bench_function(BenchmarkId::new(METHOD_ORIGINAL_READ.benchmark_name(), "purge"), |bencher| {
        bencher.iter_batched(
            common::purge,
            |request| method_original_read(&stack, request).0,
            BatchSize::SmallInput,
        );
    });
    let stack = responding_stack(interested_sink());
    group.bench_function(BenchmarkId::new(LONG_METHOD.benchmark_name(), "long_extension_method"), |bencher| {
        bencher.iter_batched(
            common::long_extension_method,
            |request| long_method(&stack, request).0,
            BatchSize::SmallInput,
        );
    });
    let setup = enriched_stack();
    group.bench_function(BenchmarkId::new(ENRICHED_THREE_SINKS.benchmark_name(), CASE), |bencher| {
        bencher.iter_batched(
            common::get,
            |request| enriched_three_sinks(&setup, request).0,
            BatchSize::SmallInput,
        );
    });
    let stack = responding_stack(filtered_sink(|name| name == ACTIVE));
    for (case, uri) in [("https", "https://example.com/books/1"), ("ftp", "ftp://example.com/books/1")] {
        group.bench_function(BenchmarkId::new(ACTIVE_REQUESTS_ONLY.benchmark_name(), case), |bencher| {
            bencher.iter_batched(
                || common::get_to(uri),
                |request| active_requests_only(&stack, request).0,
                BatchSize::SmallInput,
            );
        });
    }
    for (case, forwarded, x_forwarded_proto) in [
        ("forwarded", Some(FORWARDED_VALUE), None),
        ("x_forwarded_proto", None, Some("https")),
    ] {
        group.bench_function(BenchmarkId::new(ACTIVE_REQUESTS_ONLY.benchmark_name(), case), |bencher| {
            bencher.iter_batched(
                || common::with_scheme_sources("/books/1", forwarded, x_forwarded_proto, None),
                |request| active_requests_only(&stack, request).0,
                BatchSize::SmallInput,
            );
        });
    }
    group.bench_function(BenchmarkId::new(ACTIVE_REQUESTS_ONLY.benchmark_name(), "purge"), |bencher| {
        bencher.iter_batched(
            common::purge,
            |request| active_requests_only(&stack, request).0,
            BatchSize::SmallInput,
        );
    });
    let stack = responding_stack(filtered_sink(|name| name != ACTIVE));
    group.bench_function(BenchmarkId::new(REQUEST_EVENTS_ONLY.benchmark_name(), CASE), |bencher| {
        bencher.iter_batched(common::get, |request| request_events_only(&stack, request).0, BatchSize::SmallInput);
    });
    let stack = responding_stack(reading_sink(2));
    group.bench_function(BenchmarkId::new(COMPLETE_WITH_SERVER_ADDRESS.benchmark_name(), CASE), |bencher| {
        bencher.iter_batched(
            || common::get_to("http://example.com/books/1"),
            |request| complete_with_server_address(&stack, request).0,
            BatchSize::SmallInput,
        );
    });
    let stack = excluded_stack();
    group.bench_function(BenchmarkId::new(EXCLUDED_PATH.benchmark_name(), CASE), |bencher| {
        bencher.iter_batched(common::get, |request| excluded_path(&stack, request).0, BatchSize::SmallInput);
    });
    let stack = echoing_stack(reading_sink(1));
    group.bench_function(BenchmarkId::new(COMPLETE_STREAMED_BODY.benchmark_name(), CASE), |bencher| {
        bencher.iter_batched(
            || streamed([common::data("chunk"), Step::End]),
            |request| complete_streamed_body(&stack, request),
            BatchSize::SmallInput,
        );
    });
    group.bench_function(BenchmarkId::new(ABANDONED_BODY.benchmark_name(), CASE), |bencher| {
        bencher.iter_batched(
            || streamed([common::data("chunk"), Step::Pending]),
            |request| abandoned_body(&stack, request),
            BatchSize::SmallInput,
        );
    });
    group.bench_function(BenchmarkId::new(BODY_ERROR.benchmark_name(), CASE), |bencher| {
        bencher.iter_batched(
            || streamed([Step::Error(HttpError::validation("the page is missing"))]),
            |request| body_error(&stack, request),
            BatchSize::SmallInput,
        );
    });
    group.bench_function(BenchmarkId::new(BODY_ERROR.benchmark_name(), "connection_refused"), |bencher| {
        bencher.iter_batched(
            || streamed([Step::Error(HttpError::from(io::Error::from(ErrorKind::ConnectionRefused)))]),
            |request| body_error(&stack, request),
            BatchSize::SmallInput,
        );
    });
    group.bench_function(BenchmarkId::new(COMPLETE_WITHOUT_CONTENT.benchmark_name(), "head"), |bencher| {
        bencher.iter_batched(
            head_with_body,
            |request| complete_without_content(&stack, request),
            BatchSize::SmallInput,
        );
    });
    let stack = echoing_stack(reading_sink(2));
    group.bench_function(
        BenchmarkId::new(COMPLETE_STREAMED_BODY_WITH_SERVER_ADDRESS.benchmark_name(), CASE),
        |bencher| {
            bencher.iter_batched(
                || common::get_to("http://example.com/books/1").map(|_| common::scripted([common::data("chunk"), Step::End])),
                |request| complete_streamed_body_with_server_address(&stack, request),
                BatchSize::SmallInput,
            );
        },
    );
    for (case, handler) in [("validation", common::FAILING), ("connection_refused", common::FAILING_CHAINED)] {
        group.bench_function(BenchmarkId::new(INNER_ERROR.benchmark_name(), case), |bencher| {
            bencher.iter_batched(common::get, |request| inner_error(&handler, request).0, BatchSize::SmallInput);
        });
        let stack = failing_stack(handler);
        group.bench_function(BenchmarkId::new(HANDLER_ERROR.benchmark_name(), case), |bencher| {
            bencher.iter_batched(common::get, |request| handler_error(&stack, request).0, BatchSize::SmallInput);
        });
    }
    let stack = routed_stack(None, common::get_to("http://example.com/books"));
    group.bench_function(BenchmarkId::new(COMPLETE_WITH_ROUTE.benchmark_name(), CASE), |bencher| {
        bencher.iter_batched(
            || common::get_to("http://example.com/books"),
            |request| complete_with_route(&stack, request).0,
            BatchSize::SmallInput,
        );
    });
    let stack = runtime_routed_stack();
    group.bench_function(BenchmarkId::new(COMPLETE_WITH_RUNTIME_ROUTE.benchmark_name(), CASE), |bencher| {
        bencher.iter_batched(
            || common::get_to("http://example.com/books"),
            |request| complete_with_runtime_route(&stack, request).0,
            BatchSize::SmallInput,
        );
    });
    let book: fn() -> HttpRequest = || common::get_to("http://example.com/books/1");
    for (case, class, request) in [
        ("classified", Some(PUBLIC), book),
        ("classified_long", Some(PUBLIC), long_book),
        ("classified_five_parameters", Some(PUBLIC), five_parameters),
        ("erased", Some(SECRET), book),
        ("unclassified", None, book),
    ] {
        let stack = routed_stack(class, request());
        group.bench_function(BenchmarkId::new(COMPLETE_WITH_ROUTE_PARAMETERS.benchmark_name(), case), |bencher| {
            bencher.iter_batched(
                request,
                |request| complete_with_route_parameters(&stack, request).0,
                BatchSize::SmallInput,
            );
        });
    }
    let static_value: fn() -> HttpRequest = || with_headers(HeaderValue::from_static("120"));
    let owned_value: fn() -> HttpRequest = || with_headers(HeaderValue::from_str("120").expect("120 is a valid header value"));
    for (case, class, request) in [
        ("classified", PUBLIC, static_value),
        ("erased", SECRET, static_value),
        ("owned_value", SECRET, owned_value),
        ("three_values", SECRET, three_request_ids),
    ] {
        let stack = header_stack(class, static_value());
        group.bench_function(BenchmarkId::new(COMPLETE_WITH_HEADERS.benchmark_name(), case), |bencher| {
            bencher.iter_batched(request, |request| complete_with_headers(&stack, request).0, BatchSize::SmallInput);
        });
    }
    let logging_off = echoing_stack(reading_sink(2));
    let logging_on = response_logging_stack();
    let json_1024: fn() -> HttpRequest = || json(filled(1024));
    for (case, stack, request) in [
        ("logging_off", &logging_off, json_1024),
        ("not_matching", &logging_on, || typed("image/png", filled(1024))),
        ("bytes_1024", &logging_on, json_1024),
        ("frames_32", &logging_on, || json(frames_32())),
        ("invalid_utf8", &logging_on, || json(in_memory(&invalid_utf8()))),
        ("bytes_65536", &logging_on, || json(filled(65536))),
        ("streamed_1024", &logging_on, || json(streamed_bytes(1024))),
        ("streamed_65536", &logging_on, || json(streamed_bytes(65536))),
    ] {
        group.bench_function(BenchmarkId::new(COMPLETE_WITH_RESPONSE_BODY.benchmark_name(), case), |bencher| {
            bencher.iter_batched(
                request,
                |request| complete_with_response_body(stack, request),
                BatchSize::SmallInput,
            );
        });
    }
    let logging_on = request_logging_stack();
    let streamed_1024: fn() -> HttpRequest = || post("application/json", streamed_bytes(1024));
    for (case, stack, request) in [
        ("logging_off", &logging_off, streamed_1024),
        ("not_matching", &logging_on, || post("image/png", streamed_bytes(1024))),
        ("bytes_1024", &logging_on, || post("application/json", filled(1024))),
        ("invalid_utf8", &logging_on, || post("application/json", in_memory(&invalid_utf8()))),
        ("streamed_1024", &logging_on, streamed_1024),
        ("streamed_65536", &logging_on, || post("application/json", streamed_bytes(65536))),
        ("stalled_1024_of_65536", &logging_on, || {
            post("application/json", stalled(1024, 65536))
        }),
    ] {
        group.bench_function(BenchmarkId::new(COMPLETE_WITH_REQUEST_BODY.benchmark_name(), case), |bencher| {
            bencher.iter_batched(request, |request| complete_with_request_body(stack, request), BatchSize::SmallInput);
        });
    }
    group.finish();
}

metabench::main!(
    criterion = criterion_benchmarks,
    benchmarks = [
        INNER_ONLY,
        UNINTERESTED_SINK,
        COMPLETE_EMPTY_BODY,
        ABANDONED,
        METHOD_ORIGINAL_READ,
        LONG_METHOD,
        ENRICHED_THREE_SINKS,
        ACTIVE_REQUESTS_ONLY,
        REQUEST_EVENTS_ONLY,
        COMPLETE_WITH_SERVER_ADDRESS,
        EXCLUDED_PATH,
        COMPLETE_STREAMED_BODY,
        ABANDONED_BODY,
        BODY_ERROR,
        COMPLETE_WITHOUT_CONTENT,
        COMPLETE_STREAMED_BODY_WITH_SERVER_ADDRESS,
        INNER_ERROR,
        HANDLER_ERROR,
        COMPLETE_WITH_ROUTE,
        COMPLETE_WITH_RUNTIME_ROUTE,
        COMPLETE_WITH_ROUTE_PARAMETERS,
        COMPLETE_WITH_HEADERS,
        COMPLETE_WITH_RESPONSE_BODY,
        COMPLETE_WITH_REQUEST_BODY,
    ],
);
