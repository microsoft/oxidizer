// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! The request body that the middleware copies while the handler reads it, and logs as `http.request.body.content`.

#![allow(clippy::unwrap_used, reason = "test code")]

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use bytesbuf::BytesView;
use bytesbuf::mem::GlobalPool;
use future_assert::{FutureTestExt, poll_once};
use futures::{StreamExt, stream};
use http::header::CONTENT_TYPE;
use http::{HeaderValue, Method, StatusCode, Version};
use http_body::{Body, Frame};
use http_extensions::{HttpBody, HttpBodyBuilder, HttpBodyOptions, HttpError, HttpRequest, HttpResponse, RequestHandler};
use http_telemetry::{Server, Telemetry, TelemetryLayer};
use layered::{Execute, Layer, Service};
use observed::{Sink, Value};
use ohno::{ErrorExt, Labeled};
use tick::ClockControl;

use crate::common::{
    ABANDONED, CLIENT_ABANDONED, CLIENT_COMPLETE, CLIENT_ERROR, COMPLETE, Capture, ERROR, Echoing, PUBLIC, SECRET, Step, client, data,
    poll_frame, scripted, server,
};

const BODY: &str = "http.request.body.content";

static MEMORY: LazyLock<GlobalPool> = LazyLock::new(GlobalPool::new);

/// A server layer that logs the request bodies of `types`.
fn logging(types: &[&'static str]) -> impl FnOnce(TelemetryLayer<Server>) -> TelemetryLayer<Server> {
    move |layer| layer.log_request_bodies(types.iter().copied(), PUBLIC).unwrap()
}

/// Sends `request` through a server layer that `configure` sets up, to `handler`, which responds at the first poll.
/// Returns the response body and a capture of every event except the deltas of `http.server.active_requests`.
fn respond(
    configure: impl FnOnce(TelemetryLayer<Server>) -> TelemetryLayer<Server>,
    handler: impl RequestHandler,
    request: HttpRequest,
) -> (HttpBody, Capture) {
    let (sink, capture) = crate::common::capture_sink();
    let service = configure(server(sink)).layer(handler);
    let body = service.execute(request).unwrap_ready().unwrap().into_body();
    (body, capture)
}

/// A server layer and a client layer that log the request bodies of `types`, each over its own `handler()`, and a
/// capture of the events of each side.
fn sides<H: RequestHandler>(types: &[&'static str], handler: impl Fn() -> H) -> [(Telemetry<H>, Capture); 2] {
    let (server_sink, server_capture) = crate::common::capture_sink();
    let (client_sink, client_capture) = crate::common::capture_sink();
    [
        (
            server(server_sink)
                .log_request_bodies(types.iter().copied(), PUBLIC)
                .unwrap()
                .layer(handler()),
            server_capture,
        ),
        (
            client(client_sink)
                .log_request_bodies(types.iter().copied(), PUBLIC)
                .unwrap()
                .layer(handler()),
            client_capture,
        ),
    ]
}

/// Sends `request()` through each of [`sides`], whose handlers respond at the first poll. Returns the response body and
/// the capture of each side, the server first.
fn respond_both<H: RequestHandler>(
    types: &[&'static str],
    handler: impl Fn() -> H,
    request: impl Fn() -> HttpRequest,
) -> [(HttpBody, Capture); 2] {
    sides(types, handler).map(|(service, capture)| (service.execute(request()).unwrap_ready().unwrap().into_body(), capture))
}

/// A `POST` request over HTTP/1.1 with `body`, and with `content_type` as its `Content-Type`.
fn request(content_type: &'static str, body: HttpBody) -> HttpRequest {
    let mut request = crate::common::request(Method::POST, Version::HTTP_11).map(|_| body);
    request.headers_mut().insert(CONTENT_TYPE, HeaderValue::from_static(content_type));
    request
}

/// Polls `body` until it ends, and describes each frame: the text of a data frame, `trailers`, or the label of an
/// error.
fn read_to_end(mut body: HttpBody) -> Vec<String> {
    let mut frames = Vec::new();
    while let Poll::Ready(Some(frame)) = poll_frame(&mut body) {
        frames.push(match frame {
            Ok(frame) => match frame.into_data() {
                Ok(data) => String::from_utf8_lossy(&data.to_vec()).into_owned(),
                Err(_) => "trailers".to_owned(),
            },
            Err(error) => error.label().to_string(),
        });
    }
    frames
}

/// A handler that keeps the request body that it gets in `kept`, and responds with 200 and an empty body.
fn keeping(kept: &Arc<Mutex<Option<HttpBody>>>) -> impl RequestHandler {
    let kept = Arc::clone(kept);
    Execute::new(move |request: HttpRequest| {
        *kept.lock().unwrap() = Some(request.into_body());
        std::future::ready(Ok::<_, HttpError>(HttpResponse::new(HttpBodyBuilder::new_fake().empty())))
    })
}

/// A handler that reads the request body to its end, and then responds with 200 and an empty body.
fn reading() -> impl RequestHandler {
    Execute::new(|request: HttpRequest| async move {
        request.into_body().into_bytes().await?;
        Ok::<_, HttpError>(HttpResponse::new(HttpBodyBuilder::new_fake().empty()))
    })
}

#[test]
fn uninterested_sink_does_not_inspect_the_request_body() {
    struct Probe(Arc<AtomicUsize>);

    impl Body for Probe {
        type Data = BytesView;
        type Error = HttpError;

        fn poll_frame(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<Result<Frame<BytesView>, HttpError>>> {
            Poll::Pending
        }

        fn is_end_stream(&self) -> bool {
            // The test executes the request inline. The counter publishes no other state.
            self.0.fetch_add(1, Ordering::Relaxed);
            false
        }
    }

    let queries = Arc::new(AtomicUsize::new(0));
    let input = HttpBodyBuilder::new_fake().body(Probe(Arc::clone(&queries)));
    let capture = Capture::new(|_| false);
    let service =
        logging(&["application/json"])(server(crate::common::sink_with(&capture))).layer(crate::common::responding(StatusCode::ACCEPTED));

    let response = service.execute(request("application/json", input)).unwrap_ready().unwrap();

    assert_eq!(response.status(), StatusCode::ACCEPTED);
    assert_eq!(queries.load(Ordering::Relaxed), 0);
    assert!(capture.names().is_empty());
}

#[test]
fn matching_body_is_log_only_field() {
    let body_fields = respond_both(&["application/json"], reading, || {
        request("application/json", scripted([data(r#"{"stars":5}"#)]))
    })
    .map(|(_body, capture)| {
        let event = capture.single();
        [&event.logs, &event.dimensions].map(|fields| fields.iter().filter(|(key, _)| key.contains(".body.")).cloned().collect::<Vec<_>>())
    });

    let fields = [vec![(BODY, Value::from(r#"{"stars":5}"#))], vec![]];
    assert_eq!(body_fields, [fields.clone(), fields]);
}

#[test]
fn each_processor_redacts_request_bodies_with_its_own_redactor() {
    let (sink, captures) = crate::common::printing_erasing_and_tagging_sink();
    let services = [
        server(sink.clone())
            .log_request_bodies(["application/json"], SECRET)
            .unwrap()
            .layer(crate::common::responding(StatusCode::OK)),
        client(sink)
            .log_request_bodies(["application/json"], SECRET)
            .unwrap()
            .layer(crate::common::responding(StatusCode::OK)),
    ];

    for service in services {
        service
            .execute(request("application/json", HttpBodyBuilder::new_fake().text(r#"{"stars":5}"#)))
            .unwrap_ready()
            .unwrap();
    }

    let bodies = |capture: Capture| -> Vec<_> {
        capture
            .events()
            .iter()
            .map(|event| (event.name, event.log(BODY).cloned()))
            .collect()
    };
    let logged = |text: &'static str| vec![(COMPLETE, Some(Value::from(text))), (CLIENT_COMPLETE, Some(Value::from(text)))];
    assert_eq!(
        captures.map(bodies),
        [logged(r#"{"stars":5}"#), logged(""), logged(r#"<test/secret:{"stars":5}>"#)]
    );
}

#[test]
fn body_is_logged_only_for_covered_type() {
    let logged = |types: &[&'static str], content_type: &'static str, text: &'static str| {
        respond_both(
            types,
            || crate::common::responding(StatusCode::OK),
            || request(content_type, HttpBodyBuilder::new_fake().text(text)),
        )
        .map(|(_body, capture)| capture.single().log(BODY).cloned())
    };

    assert_eq!(
        [
            logged(&["application/json"], "application/json", "chunk"),
            logged(&["application/json"], "image/png", "chunk"),
            logged(&[], "application/json", "chunk"),
            logged(&["application/json"], "application/json", ""),
        ],
        [Some(Value::from("chunk")), None, None, Some(Value::from(""))].map(|body| [body.clone(), body])
    );
}

#[test]
fn unread_body_logs_empty_text() {
    let logged = respond_both(
        &["text/plain"],
        || crate::common::responding(StatusCode::OK),
        || request("text/plain", scripted([data("hello")])),
    )
    .map(|(_body, capture)| capture.single().log(BODY).cloned());

    assert_eq!(logged, [Some(Value::from("")), Some(Value::from(""))]);
}

#[test]
fn body_read_before_middleware_logs_empty_text() {
    let read_request = || {
        let mut body = HttpBodyBuilder::new_fake().text("hello");
        let _ = poll_frame(&mut body);
        request("text/plain", body)
    };

    let logged = respond_both(&["text/plain"], || crate::common::responding(StatusCode::OK), read_request)
        .map(|(_body, capture)| capture.single().log(BODY).cloned());

    assert_eq!(logged, [Some(Value::from("")), Some(Value::from(""))]);
}

#[test]
fn invalid_media_type_returns_error() {
    let errors = [
        Telemetry::server(Sink::noop()).log_request_bodies(["json"], PUBLIC).unwrap_err(),
        Telemetry::client(Sink::noop()).log_request_bodies(["json"], PUBLIC).unwrap_err(),
    ];

    assert_eq!(
        errors.map(|error| error.message()),
        ["'json' is not a media type", "'json' is not a media type"]
    );
}

#[test]
fn in_memory_body_stays_in_memory() {
    let kept = Arc::default();
    let (_body, capture) = respond(
        |layer| logging(&["text/plain"])(layer).body_size_limit(5),
        keeping(&kept),
        request("text/plain", HttpBodyBuilder::new_fake().text("hello world")),
    );

    let body = kept.lock().unwrap().take().unwrap();

    assert_eq!(
        (BytesView::try_from(body).unwrap().to_vec(), capture.single().log(BODY).cloned()),
        (b"hello world".to_vec(), Some(Value::from("hello")))
    );
}

#[test]
fn handler_receives_every_frame_and_error_in_order() {
    let received = |steps: Vec<Step>| {
        let (body, capture) = respond(
            |layer| logging(&["text/plain"])(layer).body_size_limit(5),
            Echoing(StatusCode::OK),
            request("text/plain", scripted(steps)),
        );
        (read_to_end(body), capture.single().log(BODY).cloned())
    };

    assert_eq!(
        [
            received(vec![data("he"), data("llo"), data(" world"), Step::Trailers]),
            received(vec![
                data("he"),
                Step::Error(HttpError::validation("the review is cut")),
                data("llo")
            ]),
        ],
        [
            (
                vec!["he".to_owned(), "llo".to_owned(), " world".to_owned(), "trailers".to_owned()],
                Some(Value::from("hello"))
            ),
            (
                vec!["he".to_owned(), "validation".to_owned(), "llo".to_owned()],
                Some(Value::from("he"))
            ),
        ]
    );
}

#[test]
fn size_hint_and_body_options_are_kept() {
    let clock = ClockControl::new();
    let bodies = HttpBodyBuilder::new(MEMORY.clone(), &clock.to_clock())
        .with_options(HttpBodyOptions::new().timeout(Duration::from_secs(10)).buffer_limit(8));
    let chunk = |text: &str| Ok::<_, HttpError>(BytesView::copied_from_slice(text.as_bytes(), &bodies));
    let kept = Arc::default();
    let send = |body: HttpBody| {
        let _response = respond(logging(&["text/plain"]), keeping(&kept), request("text/plain", body));
        kept.lock().unwrap().take().unwrap()
    };

    let sized = send(crate::common::sized_scripted([data("hello"), data(" world")]))
        .size_hint()
        .exact();
    let buffered = send(bodies.stream(stream::iter([chunk("hello"), chunk(" world")])))
        .into_bytes()
        .unwrap_ready()
        .unwrap_err();
    let mut waiting = send(bodies.stream(stream::iter([chunk("hel")]).chain(stream::pending())));
    let first = read_frame(&mut waiting);
    let pending = read_frame(&mut waiting);
    clock.advance(Duration::from_secs(10));
    let after_timeout = read_frame(&mut waiting);

    assert_eq!(
        (sized, buffered.label().as_str(), first, pending, after_timeout),
        (
            Some(11),
            "body_size_limit",
            "hel".to_owned(),
            "Pending".to_owned(),
            "body_timeout".to_owned()
        )
    );
}

/// Polls `body` once, and describes the frame as [`read_to_end`] does, or the poll when it has no frame.
fn read_frame(body: &mut HttpBody) -> String {
    match poll_frame(body) {
        Poll::Ready(Some(Ok(frame))) => String::from_utf8_lossy(&frame.into_data().unwrap().to_vec()).into_owned(),
        Poll::Ready(Some(Err(error))) => error.label().to_string(),
        poll => format!("{poll:?}"),
    }
}

#[test]
fn events_log_bytes_that_handler_read() {
    let logged = |last: fn() -> Step| {
        sides(&["text/plain"], reading).map(|(service, capture)| {
            let mut response = Box::pin(service.execute(request("text/plain", scripted([data("hel"), last()]))));
            let panic = catch_unwind(AssertUnwindSafe(|| poll_once(&mut response)))
                .err()
                .map(|payload| *payload.downcast::<&str>().unwrap());
            drop(response);
            let event = capture.single();
            (panic, event.name, event.log("error.type").cloned(), event.log(BODY).cloned())
        })
    };
    let hel = || Some(Value::from("hel"));

    assert_eq!(
        [
            logged(|| Step::End),
            logged(|| Step::Error(HttpError::validation("the review is cut"))),
            logged(|| Step::Panic),
            logged(|| Step::Pending),
        ],
        [
            [(None, COMPLETE, None, hel()), (None, CLIENT_COMPLETE, None, hel())],
            [
                (None, ERROR, Some(Value::from("validation")), hel()),
                (None, CLIENT_ERROR, Some(Value::from("validation")), hel())
            ],
            [
                (Some("the body panicked"), ERROR, Some(Value::from("panic")), hel()),
                (Some("the body panicked"), CLIENT_ERROR, Some(Value::from("panic")), hel())
            ],
            [
                (None, ABANDONED, Some(Value::from("abandoned")), hel()),
                (None, CLIENT_ABANDONED, Some(Value::from("abandoned")), hel())
            ],
        ]
    );
}
