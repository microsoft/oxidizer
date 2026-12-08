// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! The fields of the client events that come from the request URI, and the fields that
//! `dimension` adds.

#![allow(clippy::unwrap_used, reason = "test code")]

mod common;

use std::fmt::{self, Formatter};
use std::sync::Arc;

use common::{CLIENT_ABANDONED, CLIENT_COMPLETE, CLIENT_ERROR, Capture, SECRET, TOTAL_ABANDONED, TOTAL_COMPLETE, TOTAL_ERROR, client};
use data_privacy::{RedactedDisplay, Redactor, Sensitive};
use future_assert::FutureTestExt;
use http::StatusCode;
use http_extensions::{HttpBodyBuilder, HttpRequest, HttpRequestBuilder, UriTemplateLabel};
use layered::{Layer, Service};
use observed::{Sink, SinkId, Value};
use templated_uri::{BaseUri, EscapedString, PathAndQuery, PathAndQueryTemplate, Uri, UriError, templated};
use tick::SimpleClock;

/// The path of one book, with the label `book`.
#[templated(template = "/books/{book}", label = "book", unredacted)]
#[derive(Clone)]
struct LabeledBookPath {
    book: EscapedString,
}

/// The path of one review of one book. The book has the data class [`SECRET`].
#[templated(template = "/books/{book}/reviews/{review}")]
#[derive(Clone)]
struct ReviewPath {
    book: Sensitive<EscapedString>,
    #[unredacted]
    review: EscapedString,
}

/// The path of one book of one tenant. The tenant has the data class [`SECRET`].
#[templated(template = "/{tenant}/books/{book}")]
#[derive(Clone)]
struct TenantBookPath {
    tenant: Sensitive<EscapedString>,
    #[unredacted]
    book: EscapedString,
}

/// A hand-written path of book `1`, written as `/books/{book}` if the redactor redacts [`SECRET`].
#[derive(Debug)]
struct ManualBookPath;

impl RedactedDisplay for ManualBookPath {
    fn fmt(&self, redactor: &dyn Redactor, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(if redactor.redacts(&SECRET) { "/books/{book}" } else { "/books/1" })
    }
}

impl PathAndQueryTemplate for ManualBookPath {
    fn render(&self) -> String {
        String::from("/books/1")
    }

    fn to_path_and_query(&self) -> Result<http::uri::PathAndQuery, UriError> {
        Ok(http::uri::PathAndQuery::from_static("/books/1"))
    }

    fn template(&self) -> &'static str {
        "/books/{book}"
    }

    fn format_template(&self) -> &'static str {
        "/books/{book}"
    }

    fn label(&self) -> Option<&'static str> {
        None
    }
}

/// The fields `keys` of the complete event of `request`, each as a log field and as a metric
/// dimension.
fn fields<const N: usize>(request: HttpRequest, keys: [&str; N]) -> [(Option<Value>, Option<Value>); N] {
    let capture = Capture::new(|name| name == CLIENT_COMPLETE);
    client(common::sink_with(&capture))
        .layer(common::responding(StatusCode::OK))
        .execute(request)
        .unwrap_ready()
        .unwrap();
    let event = capture.single();
    keys.map(|key| (event.log(key).cloned(), event.dimension(key).cloned()))
}

/// `value` as a log field and as a metric dimension.
fn log_and_metric(value: Option<Value>) -> (Option<Value>, Option<Value>) {
    (value.clone(), value)
}

/// `request` with the extension `label`.
fn with_label(mut request: HttpRequest, label: UriTemplateLabel) -> HttpRequest {
    request.extensions_mut().insert(label);
    request
}

#[test]
fn server_address_port_and_scheme_come_from_uri() {
    let rows = [
        ("https://example.com/books/1", Some("example.com"), Some(443), "https"),
        ("http://example.com/books/1", Some("example.com"), Some(80), "http"),
        ("https://example.com:8443/books/1", Some("example.com"), Some(8443), "https"),
        ("ftp://example.com/books/1", Some("example.com"), None, "ftp"),
        ("http://[2001:db8::1]:8080/books/1", Some("[2001:db8::1]"), Some(8080), "http"),
        ("/books/1", None, None, "_OTHER"),
    ];

    assert_eq!(
        rows.map(|(uri, ..)| fields(common::get_to(uri), ["server.address", "server.port", "url.scheme"])),
        rows.map(|(_, address, port, scheme)| {
            [
                log_and_metric(address.map(Value::from)),
                log_and_metric(port.map(Value::I64)),
                log_and_metric(Some(Value::from(scheme))),
            ]
        })
    );
}

#[test]
fn url_template_comes_from_label_extension_else_templated_path_else_unknown() {
    let labeled_path = Uri::default()
        .with_base(BaseUri::from_static("https://example.com"))
        .with_path_and_query(LabeledBookPath {
            book: EscapedString::from_static("1"),
        });
    let requests = [
        with_label(common::get_book(), UriTemplateLabel::new_static("book_by_id")),
        with_label(
            common::get_to("https://example.com/books/1"),
            UriTemplateLabel::new(String::from("book_by_id")),
        ),
        HttpRequestBuilder::new_fake().get(labeled_path).build().unwrap(),
        common::get_book(),
        HttpRequestBuilder::new_fake().get("https://example.com/books/1").build().unwrap(),
        common::get_to("https://example.com/books/1"),
    ];

    assert_eq!(
        requests.map(|request| fields(request, ["url.template"])),
        ["book_by_id", "book_by_id", "book", "/books/{book}", "unknown", "unknown"]
            .map(|template| [log_and_metric(Some(Value::from(template)))])
    );
}

#[test]
fn full_url_is_redacted_by_each_processor() {
    let passthrough = Capture::new(|name| name == CLIENT_COMPLETE);
    let public = Capture::with_engine(|name| name == CLIENT_COMPLETE, common::public_engine());
    let sink = Sink::builder(SinkId::new("two_processors"))
        .clock(SimpleClock::new_frozen())
        .processors(vec![Arc::new(passthrough.clone()), Arc::new(public.clone())])
        .build();
    let service = client(sink).layer(common::responding(StatusCode::OK));

    service.execute(common::get_book()).unwrap_ready().unwrap();
    // Without a template, the path and the query of the URI are classified data.
    service
        .execute(common::get_to("https://example.com/books/1?page=2"))
        .unwrap_ready()
        .unwrap();
    // The request URI drops the slashes before the first character of the path that is not a slash. So `url.full` has
    // the slash after an erased tenant, and does not have the slash after an empty tenant, as the request URI.
    for tenant in ["acme", ""] {
        let tenant_book = Uri::default()
            .with_base(BaseUri::from_static("https://example.com"))
            .with_path_and_query(TenantBookPath {
                tenant: Sensitive::new(EscapedString::from_static(tenant), SECRET),
                book: EscapedString::from_static("1"),
            });
        service
            .execute(HttpRequestBuilder::new_fake().get(tenant_book).build().unwrap())
            .unwrap_ready()
            .unwrap();
    }
    let manual_book = Uri::default()
        .with_base(BaseUri::from_static("https://example.com"))
        .with_path_and_query(PathAndQuery::from_template(ManualBookPath));
    service
        .execute(HttpRequestBuilder::new_fake().get(manual_book).build().unwrap())
        .unwrap_ready()
        .unwrap();

    let urls = |capture: &Capture| -> Vec<_> { capture.events().iter().map(|event| event.log("url.full").cloned()).collect() };
    assert_eq!(
        [urls(&passthrough), urls(&public)],
        [
            vec![
                Some(Value::from("https://example.com/books/1")),
                Some(Value::from("https://example.com/books/1?page=2")),
                Some(Value::from("https://example.com/acme/books/1")),
                Some(Value::from("https://example.com/books/1")),
                Some(Value::from("https://example.com/books/1")),
            ],
            vec![
                Some(Value::from("https://example.com/books/")),
                Some(Value::from("https://example.com/")),
                Some(Value::from("https://example.com//books/1")),
                Some(Value::from("https://example.com/books/1")),
                Some(Value::from("https://example.com/books/{book}")),
            ],
        ]
    );
}

#[test]
fn url_full_formats_base_uri_with_redacted_path() {
    let review = Uri::default()
        .with_base(BaseUri::from_static("https://example.com/api/v1/"))
        .with_path_and_query(ReviewPath {
            book: Sensitive::new(EscapedString::from_static("1"), SECRET),
            review: EscapedString::from_static("42"),
        });
    let requests = [
        HttpRequestBuilder::new_fake().get(review).build().unwrap(),
        HttpRequestBuilder::new_fake()
            .get(BaseUri::from_static("https://example.com"))
            .build()
            .unwrap(),
        common::get_to("https://example.com/books/1?page=2"),
        common::get_to("https://example.com:443/books/1"),
        common::get_to("http://example.com:80/books/1"),
        common::get_to("http://example.com:8080/books/1"),
    ];
    let url_full = |request| {
        let capture = Capture::with_engine(|name| name == CLIENT_COMPLETE, common::tagging_engine());
        client(common::sink_with(&capture))
            .layer(common::responding(StatusCode::OK))
            .execute(request)
            .unwrap_ready()
            .unwrap();
        capture.single().log("url.full").cloned()
    };

    assert_eq!(
        requests.map(url_full),
        [
            "https://example.com/api/v1/books/<test/secret:1>/reviews/42",
            "https://example.com/",
            "https://example.com/<templated_uri/unknown_uri:/books/1?page=2>",
            "https://example.com/<templated_uri/unknown_uri:/books/1>",
            "http://example.com/<templated_uri/unknown_uri:/books/1>",
            "http://example.com:8080/<templated_uri/unknown_uri:/books/1>",
        ]
        .map(|url| Some(Value::from(url)))
    );
}

#[test]
fn url_full_is_absent_without_scheme_and_host() {
    let connect = http::Request::connect("example.com:443")
        .body(HttpBodyBuilder::new_fake().empty())
        .unwrap();

    assert_eq!(
        [connect, common::get_to("/books/1")].map(|request| fields(request, ["url.full", "server.address", "server.port"])),
        [
            [
                (None, None),
                log_and_metric(Some(Value::from("example.com"))),
                log_and_metric(Some(Value::I64(443))),
            ],
            [(None, None), (None, None), (None, None)],
        ]
    );
}

#[test]
fn url_full_is_absent_for_userinfo() {
    let capture = Capture::with_engine(|name| name == CLIENT_COMPLETE, common::tagging_engine());
    client(common::sink_with(&capture))
        .layer(common::responding(StatusCode::OK))
        .execute(common::get_to("https://user:secret@example.com/books/1?page=2"))
        .unwrap_ready()
        .unwrap();
    assert_eq!(capture.single().log("url.full"), None);
}

#[test]
fn url_full_is_absent_for_invalid_ports() {
    let capture = Capture::with_engine(|name| name == CLIENT_COMPLETE, common::tagging_engine());
    client(common::sink_with(&capture))
        .layer(common::responding(StatusCode::OK))
        .execute(common::get_to("https://example.com:65536/books/1"))
        .unwrap_ready()
        .unwrap();
    assert_eq!(capture.single().log("url.full"), None);
}

#[test]
fn dimension_adds_field_to_every_event() {
    let (sink, capture) = common::capture_sink();

    for report_total_duration in [false, true] {
        let layer = client(sink.clone())
            .report_total_duration(report_total_duration)
            .dimension("http.client.name", "books");
        layer
            .layer(common::responding(StatusCode::OK))
            .execute(common::get())
            .unwrap_ready()
            .unwrap();
        layer.layer(common::FAILING).execute(common::get()).unwrap_ready().unwrap_err();
        drop(layer.layer(common::NeverResponding).execute(common::get()));
    }

    let client_names: Vec<_> = capture
        .events()
        .iter()
        .map(|event| {
            (
                event.name,
                event.log("http.client.name").cloned(),
                event.dimension("http.client.name").cloned(),
            )
        })
        .collect();
    assert_eq!(
        client_names,
        [
            CLIENT_COMPLETE,
            CLIENT_ERROR,
            CLIENT_ABANDONED,
            TOTAL_COMPLETE,
            TOTAL_ERROR,
            TOTAL_ABANDONED
        ]
        .map(|name| (name, Some(Value::from("books")), Some(Value::from("books"))))
        .to_vec()
    );
}

#[test]
fn dimension_with_same_key_replaces_value() {
    let (sink, capture) = common::capture_sink();
    let service = client(sink)
        .dimension("http.client.name", "books")
        .dimension("fetch.runtime", "tokio")
        .dimension("http.client.name", String::from("library"))
        .layer(common::responding(StatusCode::OK));

    service.execute(common::get()).unwrap_ready().unwrap();

    let event = capture.single();
    assert_eq!(
        ["http.client.name", "fetch.runtime"].map(|key| (event.log(key).cloned(), event.dimension(key).cloned())),
        [
            log_and_metric(Some(Value::from("library"))),
            log_and_metric(Some(Value::from("tokio")))
        ]
    );
}
