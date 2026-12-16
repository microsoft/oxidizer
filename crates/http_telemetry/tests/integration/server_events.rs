// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! The events of the server and client middleware. The tests cover when the middleware emits each
//! event, their fields and metric, and the effect of the layer configuration.

#![allow(clippy::unwrap_used, reason = "test code")]

use std::cell::Cell;
use std::sync::Arc;
use std::task::Poll;
use std::time::Duration;

use future_assert::{FutureTestExt, poll_once};
use http::header::{CONTENT_TYPE, RETRY_AFTER};
use http::{HeaderValue, Method, StatusCode, Version};
use http_extensions::{HttpError, HttpRequest, HttpResponse};
use layered::{Execute, Layer, Service};
use observed::enrichment::EnrichFnExt;
use observed::{Severity, Sink, SinkId, Value};
use observed_testing::MockProcessor;
use tick::{ClockControl, SimpleClock};

use crate::common::{
    ABANDONED, ACTIVE, CLIENT_ABANDONED, CLIENT_COMPLETE, CLIENT_DURATION, CLIENT_ERROR, COMPLETE, Capture, Captured, DURATION, Echoing,
    PUBLIC, Probe, REQUEST_ID, Step, TOTAL_ABANDONED, TOTAL_COMPLETE, TOTAL_DURATION, TOTAL_ERROR, Tenant, client, client_duration, data,
    duration, poll_frame, scripted, server, sorted, total_duration,
};

#[test]
fn server_complete_event_reports_method_scheme_status_version_and_duration() {
    let (sink, capture) = crate::common::capture_sink();
    let clock = ClockControl::new();
    let service = server(sink).clock(clock.to_simple_clock()).layer(crate::common::responding_after(
        &clock,
        Duration::from_millis(125),
        StatusCode::OK,
    ));

    let response = service
        .execute(crate::common::get_to("https://example.com/books/1"))
        .unwrap_ready()
        .unwrap();

    assert_eq!(
        (response.status(), capture.single()),
        (
            StatusCode::OK,
            Captured {
                name: COMPLETE,
                severity: Some(Severity::Info),
                message: Some("HTTP server request completed".into()),
                logs: vec![
                    ("http.request.method", Value::from("GET")),
                    ("url.scheme", Value::from("https")),
                    ("network.protocol.name", Value::from("http")),
                    ("network.protocol.version", Value::from("1.1")),
                    ("server.address", Value::from("example.com")),
                    ("server.port", Value::I64(443)),
                    ("url.path", Value::from("/books/1")),
                    ("http.response.status_code", Value::I64(200)),
                    (DURATION, Value::F64(0.125)),
                ],
                dimensions: vec![
                    ("http.request.method", Value::from("GET")),
                    ("url.scheme", Value::from("https")),
                    ("network.protocol.name", Value::from("http")),
                    ("network.protocol.version", Value::from("1.1")),
                    ("server.address", Value::from("example.com")),
                    ("server.port", Value::I64(443)),
                    ("http.response.status_code", Value::I64(200)),
                ],
                measurements: vec![duration(0.125)],
                enrichments: vec![],
            }
        )
    );
}

#[test]
fn server_dropped_future_reports_abandoned_without_status() {
    let capture = Capture::new(|name| name == ABANDONED);
    let clock = ClockControl::new();
    let service = server(crate::common::sink_with(&capture))
        .clock(clock.to_simple_clock())
        .layer(crate::common::NeverResponding);

    let mut future = Box::pin(service.execute(crate::common::get_to("https://example.com/books/1")));
    assert!(poll_once(&mut future).is_pending());
    clock.advance(Duration::from_millis(40));
    drop(future);

    assert_eq!(
        capture.single(),
        Captured {
            name: ABANDONED,
            severity: Some(Severity::Warn),
            message: Some("HTTP server request abandoned".into()),
            logs: vec![
                ("http.request.method", Value::from("GET")),
                ("url.scheme", Value::from("https")),
                ("network.protocol.name", Value::from("http")),
                ("network.protocol.version", Value::from("1.1")),
                ("server.address", Value::from("example.com")),
                ("server.port", Value::I64(443)),
                ("url.path", Value::from("/books/1")),
                ("error.type", Value::from("abandoned")),
                (DURATION, Value::F64(0.04)),
            ],
            dimensions: vec![
                ("http.request.method", Value::from("GET")),
                ("url.scheme", Value::from("https")),
                ("network.protocol.name", Value::from("http")),
                ("network.protocol.version", Value::from("1.1")),
                ("server.address", Value::from("example.com")),
                ("server.port", Value::I64(443)),
                ("error.type", Value::from("abandoned")),
            ],
            measurements: vec![duration(0.04)],
            enrichments: vec![],
        }
    );
}

#[test]
fn url_scheme_is_http_https_or_other() {
    let scheme_of = |uri: &'static str| {
        let capture = Capture::new(|name| name == COMPLETE);
        let service = server(crate::common::sink_with(&capture)).layer(crate::common::responding(StatusCode::OK));
        service.execute(crate::common::get_to(uri)).unwrap_ready().unwrap();
        let event = capture.single();
        (event.log("url.scheme").cloned(), event.dimension("url.scheme").cloned())
    };

    assert_eq!(
        [
            "http://example.com/books/1",
            "https://example.com/books/1",
            "ftp://example.com/books/1"
        ]
        .map(scheme_of),
        ["http", "https", "_OTHER"].map(|scheme| (Some(Value::from(scheme)), Some(Value::from(scheme))))
    );
}

#[test]
fn known_methods_keep_their_names() {
    let (sink, capture) = crate::common::capture_sink();
    let service = server(sink).layer(crate::common::responding(StatusCode::OK));
    let names = ["GET", "POST", "PUT", "DELETE", "PATCH", "HEAD", "OPTIONS", "CONNECT", "TRACE"];

    for name in names {
        let method = Method::from_bytes(name.as_bytes()).unwrap();
        service
            .execute(crate::common::request(method, Version::HTTP_11))
            .unwrap_ready()
            .unwrap();
    }

    let methods: Vec<_> = capture
        .events()
        .iter()
        .map(|event| event.log("http.request.method").cloned())
        .collect();
    assert_eq!(methods, names.map(|name| Some(Value::from(name))).to_vec());
}

#[test]
fn unknown_method_meters_other_and_logs_original() {
    let (sink, capture) = crate::common::capture_sink();

    server(sink.clone())
        .layer(crate::common::responding(StatusCode::OK))
        .execute(crate::common::purge())
        .unwrap_ready()
        .unwrap();
    client(sink)
        .layer(crate::common::responding(StatusCode::OK))
        .execute(crate::common::purge())
        .unwrap_ready()
        .unwrap();

    let events = capture.events();
    let fields: Vec<_> = events
        .iter()
        .map(|event| (event.name, sorted(&event.logs), sorted(&event.dimensions)))
        .collect();
    assert_eq!(
        fields,
        vec![
            (
                COMPLETE,
                sorted(&[
                    ("http.request.method", Value::from("_OTHER")),
                    ("http.request.method_original", Value::from("PURGE")),
                    ("network.protocol.name", Value::from("http")),
                    ("network.protocol.version", Value::from("1.1")),
                    ("url.path", Value::from("/books/1")),
                    ("http.response.status_code", Value::I64(200)),
                    (DURATION, Value::F64(0.0)),
                ]),
                sorted(&[
                    ("http.request.method", Value::from("_OTHER")),
                    ("network.protocol.name", Value::from("http")),
                    ("network.protocol.version", Value::from("1.1")),
                    ("http.response.status_code", Value::I64(200)),
                ]),
            ),
            (
                CLIENT_COMPLETE,
                sorted(&[
                    ("http.request.method", Value::from("_OTHER")),
                    ("http.request.method_original", Value::from("PURGE")),
                    ("url.scheme", Value::from("_OTHER")),
                    ("network.protocol.name", Value::from("http")),
                    ("network.protocol.version", Value::from("1.1")),
                    ("url.template", Value::from("unknown")),
                    ("http.response.status_code", Value::I64(200)),
                    (CLIENT_DURATION, Value::F64(0.0)),
                ]),
                sorted(&[
                    ("http.request.method", Value::from("_OTHER")),
                    ("url.scheme", Value::from("_OTHER")),
                    ("network.protocol.name", Value::from("http")),
                    ("network.protocol.version", Value::from("1.1")),
                    ("url.template", Value::from("unknown")),
                    ("http.response.status_code", Value::I64(200)),
                ]),
            ),
        ]
    );
}

#[test]
fn protocol_version_uses_open_telemetry_values() {
    let (sink, capture) = crate::common::capture_sink();
    let versions = [
        Version::HTTP_09,
        Version::HTTP_10,
        Version::HTTP_11,
        Version::HTTP_2,
        Version::HTTP_3,
    ];
    // The server records the version of the request, and the client the version of the response. So
    // the server gets each version and responds with HTTP/1.1, and the client sends HTTP/1.1 and gets
    // a response with each version.
    let service = server(sink.clone()).layer(crate::common::responding(StatusCode::OK));
    for version in versions {
        service
            .execute(crate::common::request(Method::GET, version))
            .unwrap_ready()
            .unwrap();
    }
    for version in versions {
        let handler = Execute::new(move |request: HttpRequest| {
            let mut response = HttpResponse::new(request.into_body());
            *response.version_mut() = version;
            async move { Ok::<_, HttpError>(response) }
        });
        client(sink.clone())
            .layer(handler)
            .execute(crate::common::request(Method::GET, Version::HTTP_11))
            .unwrap_ready()
            .unwrap();
    }

    let versions: Vec<_> = capture
        .events()
        .iter()
        .map(|event| (event.name, event.log("network.protocol.version").cloned()))
        .collect();
    let expected = |name| ["_OTHER", "1.0", "1.1", "2", "3"].map(|version| (name, Some(Value::from(version))));
    assert_eq!(versions, [expected(COMPLETE), expected(CLIENT_COMPLETE)].concat());
}

#[test]
fn start_scope_enrichment_reaches_server_and_client_events() {
    let capture = Capture::new(|_| true);
    let sink = crate::common::sink_with(&capture);
    let completing = [
        server(sink.clone()).layer(crate::common::responding(StatusCode::OK)),
        client(sink.clone()).layer(crate::common::responding(StatusCode::OK)),
    ];
    let abandoning = [
        server(sink.clone()).layer(crate::common::NeverResponding),
        client(sink.clone()).layer(crate::common::NeverResponding),
    ];
    let streaming = server(sink.clone()).layer(Echoing(StatusCode::OK));
    let streamed_request = crate::common::get().map(|_| scripted([data("chunk"), Step::End]));

    let (complete, abandoned, streamed) = (|| {
        (
            completing.each_ref().map(|service| service.execute(crate::common::get())),
            abandoning.each_ref().map(|service| service.execute(crate::common::get())),
            streaming.execute(streamed_request),
        )
    })
    .enrich(&sink, Tenant { tenant: "contoso" })();
    for response in complete {
        response.unwrap_ready().unwrap();
    }
    drop(abandoned);
    // The guard moves into the response body, which ends after the scope.
    let mut body = streamed.unwrap_ready().unwrap().into_body();
    let _ = poll_frame(&mut body);
    let _ = poll_frame(&mut body);

    let enrichments: Vec<_> = capture.events().into_iter().map(|event| (event.name, event.enrichments)).collect();
    let tenant = vec![("tenant", Value::from("contoso"))];
    assert_eq!(
        enrichments,
        [
            ACTIVE,
            ACTIVE,
            ACTIVE,
            COMPLETE,
            ACTIVE,
            CLIENT_COMPLETE,
            ABANDONED,
            ACTIVE,
            CLIENT_ABANDONED,
            COMPLETE,
            ACTIVE
        ]
        .map(|name| (name, tenant.clone()))
        .to_vec()
    );
}

#[test]
fn interest_is_checked_for_each_request() {
    let probe = Probe::default();
    let service = server(crate::common::probe_sink(&probe)).layer(crate::common::responding(StatusCode::IM_A_TEAPOT));

    let uninterested = service.execute(crate::common::get()).unwrap_ready().unwrap();
    probe.set_interested(true);
    service.execute(crate::common::get()).unwrap_ready().unwrap();

    assert_eq!(
        (uninterested.status(), probe.received()),
        (StatusCode::IM_A_TEAPOT, vec![ACTIVE, COMPLETE, ACTIVE])
    );
}

#[test]
fn completion_interest_skips_error_and_abandonment_probes() {
    std::thread_local! {
        static OTHER_PROBES: Cell<usize> = const { Cell::new(0) };
    }

    let capture = Capture::new(|name| {
        if matches!(name, crate::common::ERROR | ABANDONED) {
            OTHER_PROBES.set(OTHER_PROBES.get() + 1);
        }
        name == COMPLETE
    });
    let service = server(crate::common::sink_with(&capture)).layer(crate::common::responding(StatusCode::OK));
    let before = OTHER_PROBES.get();

    let response = service.execute(crate::common::get()).unwrap_ready().unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(capture.names(), vec![COMPLETE]);
    assert_eq!(OTHER_PROBES.get(), before);
}

#[test]
fn interest_is_checked_at_request_start() {
    let probe = Probe::default();
    let sink = crate::common::probe_sink(&probe);
    let services = [
        server(sink.clone()).layer(crate::common::NeverResponding),
        client(sink).layer(crate::common::NeverResponding),
    ];

    let uninterested = services.each_ref().map(|service| service.execute(crate::common::get()));
    probe.set_interested(true);
    let interested = services.each_ref().map(|service| service.execute(crate::common::get()));
    drop(uninterested);
    drop(interested);

    assert_eq!(probe.received(), vec![ACTIVE, ABANDONED, ACTIVE, CLIENT_ABANDONED]);
}

#[test]
fn client_complete_event_reports_method_status_version_and_duration() {
    let (sink, capture) = crate::common::capture_sink();
    let clock = ClockControl::new();
    // On the client, a status from 500 to 599 is a complete request, without `error.type`.
    let service = client(sink).clock(clock.to_simple_clock()).layer(crate::common::responding_after(
        &clock,
        Duration::from_millis(125),
        StatusCode::SERVICE_UNAVAILABLE,
    ));

    let response = service.execute(crate::common::get_book()).unwrap_ready().unwrap();

    assert_eq!(
        (response.status(), capture.single()),
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Captured {
                name: CLIENT_COMPLETE,
                severity: Some(Severity::Warn),
                message: Some("HTTP client request completed".into()),
                logs: vec![
                    ("http.request.method", Value::from("GET")),
                    ("url.scheme", Value::from("https")),
                    ("network.protocol.name", Value::from("http")),
                    ("network.protocol.version", Value::from("1.1")),
                    ("server.address", Value::from("example.com")),
                    ("server.port", Value::I64(443)),
                    ("url.template", Value::from("/books/{book}")),
                    ("url.full", Value::from("https://example.com/books/1")),
                    ("http.response.status_code", Value::I64(503)),
                    (CLIENT_DURATION, Value::F64(0.125)),
                ],
                dimensions: vec![
                    ("http.request.method", Value::from("GET")),
                    ("url.scheme", Value::from("https")),
                    ("network.protocol.name", Value::from("http")),
                    ("network.protocol.version", Value::from("1.1")),
                    ("server.address", Value::from("example.com")),
                    ("server.port", Value::I64(443)),
                    ("url.template", Value::from("/books/{book}")),
                    ("http.response.status_code", Value::I64(503)),
                ],
                measurements: vec![client_duration(0.125)],
                enrichments: vec![],
            }
        )
    );
}

#[test]
fn client_dropped_future_reports_abandoned_without_status() {
    let capture = Capture::new(|name| name == CLIENT_ABANDONED);
    let clock = ClockControl::new();
    let service = client(crate::common::sink_with(&capture))
        .clock(clock.to_simple_clock())
        .layer(crate::common::NeverResponding);

    let mut future = Box::pin(service.execute(crate::common::get_book()));
    assert!(poll_once(&mut future).is_pending());
    clock.advance(Duration::from_millis(40));
    drop(future);

    assert_eq!(
        capture.single(),
        Captured {
            name: CLIENT_ABANDONED,
            severity: Some(Severity::Warn),
            message: Some("HTTP client request abandoned".into()),
            logs: vec![
                ("http.request.method", Value::from("GET")),
                ("url.scheme", Value::from("https")),
                ("server.address", Value::from("example.com")),
                ("server.port", Value::I64(443)),
                ("url.template", Value::from("/books/{book}")),
                ("url.full", Value::from("https://example.com/books/1")),
                ("error.type", Value::from("abandoned")),
                (CLIENT_DURATION, Value::F64(0.04)),
            ],
            dimensions: vec![
                ("http.request.method", Value::from("GET")),
                ("url.scheme", Value::from("https")),
                ("server.address", Value::from("example.com")),
                ("server.port", Value::I64(443)),
                ("url.template", Value::from("/books/{book}")),
                ("error.type", Value::from("abandoned")),
            ],
            measurements: vec![client_duration(0.04)],
            enrichments: vec![],
        }
    );
}

#[test]
fn report_total_duration_switches_to_total_events() {
    let events_of = |enabled: bool| {
        let (sink, capture) = crate::common::capture_sink();
        let layer = client(sink).report_total_duration(enabled);
        layer
            .layer(crate::common::responding(StatusCode::OK))
            .execute(crate::common::get())
            .unwrap_ready()
            .unwrap();
        layer
            .layer(crate::common::FAILING)
            .execute(crate::common::get())
            .unwrap_ready()
            .unwrap_err();
        // The future is dropped before its first poll.
        drop(layer.layer(crate::common::NeverResponding).execute(crate::common::get()));
        let events: Vec<_> = capture
            .events()
            .into_iter()
            .map(|event| (event.name, event.severity, event.message, event.measurements))
            .collect();
        events
    };

    assert_eq!(
        [events_of(true), events_of(false)],
        [
            vec![
                (
                    TOTAL_COMPLETE,
                    Some(Severity::Info),
                    Some("HTTP client request with all its retries completed".into()),
                    vec![total_duration(0.0)]
                ),
                (
                    TOTAL_ERROR,
                    Some(Severity::Error),
                    Some("HTTP client request with all its retries failed".into()),
                    vec![total_duration(0.0)]
                ),
                (
                    TOTAL_ABANDONED,
                    Some(Severity::Warn),
                    Some("HTTP client request with all its retries abandoned".into()),
                    vec![total_duration(0.0)]
                ),
            ],
            vec![
                (
                    CLIENT_COMPLETE,
                    Some(Severity::Info),
                    Some("HTTP client request completed".into()),
                    vec![client_duration(0.0)]
                ),
                (
                    CLIENT_ERROR,
                    Some(Severity::Error),
                    Some("HTTP client request failed".into()),
                    vec![client_duration(0.0)]
                ),
                (
                    CLIENT_ABANDONED,
                    Some(Severity::Warn),
                    Some("HTTP client request abandoned".into()),
                    vec![client_duration(0.0)]
                ),
            ],
        ]
    );
}

#[test]
fn total_events_have_the_fields_of_the_events_they_replace() {
    let fields_of = |report_total_duration: bool| {
        let (sink, capture) = crate::common::capture_sink();
        let layer = client(sink)
            .report_total_duration(report_total_duration)
            .log_exception_messages(true)
            .dimension("region", "west")
            .request_header_data_classes([(REQUEST_ID, PUBLIC)])
            .response_header_data_classes([(RETRY_AFTER, PUBLIC)])
            .log_request_bodies(["application/json"], PUBLIC)
            .unwrap()
            .log_response_bodies(["application/json"], PUBLIC)
            .unwrap();
        let request = || {
            let mut request = crate::common::with_headers(HeaderValue::from_static("120")).map(|_| crate::common::in_memory(b"{}"));
            *request.method_mut() = Method::from_bytes(b"PURGE").unwrap();
            request
                .headers_mut()
                .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
            request
        };
        for status in [StatusCode::OK, StatusCode::SERVICE_UNAVAILABLE] {
            crate::common::read_to_end(&layer.layer(Echoing(status)), request());
        }
        layer.layer(crate::common::FAILING).execute(request()).unwrap_ready().unwrap_err();
        // The future is dropped before its first poll.
        drop(layer.layer(crate::common::NeverResponding).execute(request()));
        capture
            .events()
            .into_iter()
            .map(|event| {
                // The total events log the duration under their own key.
                let logs: Vec<_> = event
                    .logs
                    .into_iter()
                    .map(|(key, value)| (if key == TOTAL_DURATION { CLIENT_DURATION } else { key }, value))
                    .collect();
                [sorted(&logs), sorted(&event.dimensions)].map(|fields| fields.into_iter().cloned().collect::<Vec<_>>())
            })
            .collect::<Vec<_>>()
    };

    assert_eq!(fields_of(true), fields_of(false));
}

#[test]
fn client_complete_severity_but_not_fields_depends_on_status() {
    let event_of = |report_total_duration: bool, code: u16| {
        let (sink, capture) = crate::common::capture_sink();
        let service = client(sink)
            .report_total_duration(report_total_duration)
            .dimension("region", "west")
            .request_header_data_classes([(REQUEST_ID, PUBLIC)])
            .response_header_data_classes([(RETRY_AFTER, PUBLIC)])
            .log_request_bodies(["application/json"], PUBLIC)
            .unwrap()
            .log_response_bodies(["application/json"], PUBLIC)
            .unwrap()
            .layer(Echoing(StatusCode::from_u16(code).unwrap()));
        let mut request = crate::common::with_headers(HeaderValue::from_static("120")).map(|_| crate::common::in_memory(b"{}"));
        request
            .headers_mut()
            .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        crate::common::read_to_end(&service, request);
        capture.single()
    };
    let summary = |event: &Captured| (event.name, event.severity, event.message.clone(), event.measurements.clone());
    let fields_without_status = |event: &Captured| {
        [&event.logs, &event.dimensions].map(|fields| {
            sorted(fields)
                .into_iter()
                .filter(|(key, _)| *key != "http.response.status_code")
                .cloned()
                .collect::<Vec<_>>()
        })
    };
    let complete = |severity| {
        (
            CLIENT_COMPLETE,
            Some(severity),
            Some("HTTP client request completed".into()),
            vec![client_duration(0.0)],
        )
    };
    let total = |severity| {
        (
            TOTAL_COMPLETE,
            Some(severity),
            Some("HTTP client request with all its retries completed".into()),
            vec![total_duration(0.0)],
        )
    };
    let codes = [399, 400, 599, 600];
    let events = [false, true].map(|report_total_duration| codes.map(|code| event_of(report_total_duration, code)));

    assert_eq!(
        events.each_ref().map(|events| events.each_ref().map(summary)),
        [
            [
                complete(Severity::Info),
                complete(Severity::Warn),
                complete(Severity::Warn),
                complete(Severity::Info)
            ],
            [
                total(Severity::Info),
                total(Severity::Error),
                total(Severity::Error),
                total(Severity::Info)
            ],
        ]
    );
    // Except the status code, the events of one setting have the fields of the event for the status 399.
    assert_eq!(
        events.each_ref().map(|events| events.each_ref().map(fields_without_status)),
        events
            .each_ref()
            .map(|events| events.each_ref().map(|_| fields_without_status(&events[0])))
    );
}

#[test]
fn processor_interested_only_in_total_events_receives_them() {
    let capture = Capture::new(|name| name == TOTAL_COMPLETE);
    let service = client(crate::common::sink_with(&capture))
        .report_total_duration(true)
        .layer(crate::common::responding(StatusCode::OK));

    service.execute(crate::common::get()).unwrap_ready().unwrap();

    assert_eq!(capture.names(), vec![TOTAL_COMPLETE]);
}

#[test]
fn processor_interested_only_in_complete_events_at_warn_or_above_receives_them() {
    let names_of = |report_total_duration: bool| {
        let processor = MockProcessor::with_filter(|description| {
            matches!(description.name(), CLIENT_COMPLETE | TOTAL_COMPLETE)
                && description.log().is_some_and(|log| log.severity() >= Severity::Warn)
        });
        let sink = Sink::builder(SinkId::new("warn"))
            .clock(SimpleClock::new_frozen())
            .processors(vec![Arc::new(processor.clone())])
            .build();
        client(sink)
            .report_total_duration(report_total_duration)
            .layer(crate::common::responding(StatusCode::SERVICE_UNAVAILABLE))
            .execute(crate::common::get())
            .unwrap_ready()
            .unwrap();
        processor.events().iter().map(|event| event.name().to_owned()).collect::<Vec<_>>()
    };

    assert_eq!([names_of(false), names_of(true)], [vec![CLIENT_COMPLETE], vec![TOTAL_COMPLETE]]);
}

#[test]
fn client_finishes_at_handler_return_without_reading_body() {
    let (sink, capture) = crate::common::capture_sink();
    let service = client(sink).layer(Echoing(StatusCode::OK));

    let mut body = service
        .execute(crate::common::get().map(|_| scripted([data("chunk"), Step::End])))
        .unwrap_ready()
        .unwrap()
        .into_body();
    let names = capture.names();
    let Poll::Ready(Some(Ok(frame))) = poll_frame(&mut body) else {
        panic!("the first poll must return the frame that the handler sent");
    };

    assert_eq!(
        (names, frame.into_data().unwrap().to_vec()),
        (vec![CLIENT_COMPLETE], b"chunk".to_vec())
    );
}

#[test]
fn layer_and_middleware_debug_output_names_their_types() {
    let (sink, _capture) = crate::common::capture_sink();
    let layer = server(sink);
    let service = layer.layer(Echoing(StatusCode::OK));

    assert_eq!(
        [format!("{layer:?}"), format!("{service:?}")],
        [
            "http_telemetry::telemetry::TelemetryLayer<http_telemetry::server::layer::Server> { .. }",
            "http_telemetry::telemetry::Telemetry<integration::common::Echoing> { inner: Echoing(200), .. }",
        ]
    );
}
