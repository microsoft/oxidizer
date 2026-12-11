// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! The configuration of HTTP telemetry: `config` and the JSON form of the configuration types.

#![allow(clippy::unwrap_used, reason = "test code")]

mod common;

use std::error::Error;
use std::future::poll_fn;
use std::pin::pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll, Waker};
use std::thread;

use common::{Captured, Echoing, FAILING, Failing, PUBLIC, REQUEST_ID, client, poll_frame, read_to_end, server};
use http::header::RETRY_AFTER;
use http::{HeaderValue, StatusCode};
use http_extensions::{HttpRequest, HttpResponse};
use http_telemetry::{BodyLoggingConfig, ClientConfig, ConfigHandle, MediaType, ServerConfig, Telemetry, TelemetryLayer};
use layered::{Layer, Service};
use observed::Sink;
use ohno::ErrorLabel;
use templated_uri::BasePath;

#[routerama::resolver]
#[expect(
    dead_code,
    reason = "the middleware reads the route table of the resolver, not the captured fields"
)]
enum Route<'p> {
    #[route(GET, "/books/{book}")]
    GetBook { book: &'p str },
}

/// A `GET` request to `/books/1` with a JSON body of 8 bytes and the headers `x-request-id` and `retry-after`.
/// [`Echoing`] sends the body and the headers back.
fn json_with_headers() -> HttpRequest {
    let mut request = common::json(common::filled(8));
    request.headers_mut().insert(REQUEST_ID, HeaderValue::from_static("7"));
    request.headers_mut().insert(RETRY_AFTER, HeaderValue::from_static("120"));
    request
}

/// The events that the layer of `build` emits for [`json_with_headers`], for a request to `/health/live` and for a
/// request that [`FAILING`] fails.
fn events_of<R>(build: impl FnOnce(Sink) -> TelemetryLayer<R>) -> Vec<Captured>
where
    TelemetryLayer<R>: Layer<Echoing, Service = Telemetry<Echoing>> + Layer<Failing, Service = Telemetry<Failing>>,
{
    let (sink, capture) = common::tagging_capture_sink();
    let layer = build(sink);
    read_to_end(&layer.layer(Echoing(StatusCode::OK)), json_with_headers());
    read_to_end(
        &layer.layer(Echoing(StatusCode::OK)),
        common::get_to("http://example.com/health/live"),
    );
    common::send(&layer.layer(FAILING), common::get()).unwrap_err();
    capture.events()
}

fn custom_labels(_error: &(dyn Error + 'static)) -> ErrorLabel {
    ErrorLabel::from_static("custom")
}

#[test]
fn config_removes_the_options_that_earlier_method_calls_set() {
    let mut server_config = ServerConfig::default();
    server_config.request_header_data_classes.insert(REQUEST_ID, PUBLIC);
    let mut client_config = ClientConfig::default();
    client_config.request_header_data_classes.insert(REQUEST_ID, PUBLIC);

    let configured = (
        events_of(|sink| {
            server(sink)
                .excluded_paths([BasePath::from_static("/health/")])
                .request_header_data_classes([(RETRY_AFTER, PUBLIC)])
                .log_request_bodies(common::media_types(&["application/json"]), PUBLIC)
                .config(&server_config)
        }),
        events_of(|sink| {
            client(sink)
                .request_header_data_classes([(RETRY_AFTER, PUBLIC)])
                .log_response_bodies(common::media_types(&["application/json"]), PUBLIC)
                .config(&client_config)
        }),
    );

    assert_eq!(
        configured,
        (
            events_of(|sink| server(sink).request_header_data_classes([(REQUEST_ID, PUBLIC)])),
            events_of(|sink| client(sink).request_header_data_classes([(REQUEST_ID, PUBLIC)])),
        )
    );
}

#[test]
fn config_keeps_the_options_that_a_configuration_does_not_hold() {
    let bodies = BodyLoggingConfig::new(common::media_types(&["application/json"]), PUBLIC);
    let mut server_config = ServerConfig::default();
    server_config.route_parameter_data_classes.insert("book".to_owned(), PUBLIC);
    server_config.log_request_bodies = Some(bodies.clone());
    let mut client_config = ClientConfig::default();
    client_config.log_request_bodies = Some(bodies);

    let configured = (
        events_of(|sink| {
            server(sink)
                .route_resolver(Route::resolver())
                .body_size_limit(4)
                .config(&server_config)
        }),
        events_of(|sink| {
            client(sink)
                .error_labels_with(custom_labels)
                .dimension("http.client.name", "books")
                .report_total_duration(true)
                .body_size_limit(4)
                .config(&client_config)
        }),
    );

    assert_eq!(
        configured,
        (
            events_of(|sink| {
                server(sink)
                    .route_resolver(Route::resolver())
                    .route_parameter_data_classes([("book", PUBLIC)])
                    .log_request_bodies(common::media_types(&["application/json"]), PUBLIC)
                    .body_size_limit(4)
            }),
            events_of(|sink| {
                client(sink)
                    .error_labels_with(custom_labels)
                    .dimension("http.client.name", "books")
                    .report_total_duration(true)
                    .log_request_bodies(common::media_types(&["application/json"]), PUBLIC)
                    .body_size_limit(4)
            }),
        )
    );
}

#[test]
fn text_that_is_not_a_media_type_fails() {
    let errors = ["json", "text/*", "application", "*/*"].map(|text| MediaType::new(text).unwrap_err().to_string());

    assert_eq!(
        errors,
        [
            "'json' is not a media type",
            "'text/*' is not a media type",
            "'application' is not a media type",
            "'*/*' is not a media type",
        ]
    );
}

/// The bodies of `application/json`, with the data class [`PUBLIC`].
fn json_bodies() -> BodyLoggingConfig {
    BodyLoggingConfig::new(common::media_types(&["application/json"]), PUBLIC)
}

/// The events that the layer of `build` emits for [`json_with_headers`].
fn request_events<R>(build: impl FnOnce(Sink) -> TelemetryLayer<R>) -> Vec<Captured>
where
    TelemetryLayer<R>: Layer<Echoing, Service = Telemetry<Echoing>>,
{
    let (sink, capture) = common::tagging_capture_sink();
    read_to_end(&build(sink).layer(Echoing(StatusCode::OK)), json_with_headers());
    capture.events()
}

/// The events of two [`json_with_headers`] requests through one service of the layer of `build`. Between the requests,
/// `update` gets the handle of the layer.
fn events_around_update<R>(build: impl FnOnce(Sink) -> TelemetryLayer<R>, update: impl FnOnce(&ConfigHandle<R>)) -> Vec<Captured>
where
    R: Clone,
    TelemetryLayer<R>: Layer<Echoing, Service = Telemetry<Echoing>>,
{
    let (sink, capture) = common::tagging_capture_sink();
    let (layer, handle) = build(sink).config_handle();
    let service = layer.layer(Echoing(StatusCode::OK));
    read_to_end(&service, json_with_headers());
    update(&handle);
    read_to_end(&service, json_with_headers());
    capture.events()
}

#[test]
fn update_from_another_thread_changes_the_requests_that_start_after_it() {
    let mut server_config = ServerConfig::default();
    server_config.request_header_data_classes.insert(REQUEST_ID, PUBLIC);
    server_config.log_request_bodies = Some(json_bodies());
    let mut client_config = ClientConfig::default();
    client_config.request_header_data_classes.insert(REQUEST_ID, PUBLIC);
    client_config.log_request_bodies = Some(json_bodies());

    let updated = (
        events_around_update(server, |handle| {
            thread::scope(|scope| {
                scope.spawn(|| handle.update(&server_config));
            });
        }),
        events_around_update(client, |handle| {
            thread::scope(|scope| {
                scope.spawn(|| handle.update(&client_config));
            });
        }),
    );

    assert_eq!(
        updated,
        (
            [request_events(server), request_events(|sink| server(sink).config(&server_config))].concat(),
            [request_events(client), request_events(|sink| client(sink).config(&client_config))].concat(),
        )
    );
}

/// Responds as [`Echoing`] does, once the flag is set. Until then, the future of the response is pending.
struct EchoingWhenAllowed(Arc<AtomicBool>);

impl Service<HttpRequest> for EchoingWhenAllowed {
    type Out = http_extensions::Result<HttpResponse>;

    fn execute(&self, input: HttpRequest) -> impl Future<Output = Self::Out> + Send {
        let allowed = Arc::clone(&self.0);
        async move {
            poll_fn(|_| {
                if allowed.load(Ordering::Relaxed) {
                    Poll::Ready(())
                } else {
                    Poll::Pending
                }
            })
            .await;
            Echoing(StatusCode::OK).execute(input).await
        }
    }
}

/// The events of one [`json_with_headers`] request through the layer of `build`. `update` gets the handle of the layer
/// after the request starts and before the handler responds.
fn events_of_update_before_the_response<R>(
    build: impl FnOnce(Sink) -> TelemetryLayer<R>,
    update: impl FnOnce(&ConfigHandle<R>),
) -> Vec<Captured>
where
    TelemetryLayer<R>: Layer<EchoingWhenAllowed, Service = Telemetry<EchoingWhenAllowed>>,
{
    let (sink, capture) = common::tagging_capture_sink();
    let (layer, handle) = build(sink).config_handle();
    let allowed = Arc::new(AtomicBool::new(false));
    let service = layer.layer(EchoingWhenAllowed(Arc::clone(&allowed)));
    let mut context = Context::from_waker(Waker::noop());
    let mut response = pin!(service.execute(json_with_headers()));

    assert!(response.as_mut().poll(&mut context).is_pending());
    update(&handle);
    allowed.store(true, Ordering::Relaxed);
    let Poll::Ready(response) = response.poll(&mut context) else {
        unreachable!("the handler responds once it is allowed to");
    };
    let mut body = response.unwrap().into_body();
    while let Poll::Ready(Some(frame)) = poll_frame(&mut body) {
        drop(frame);
    }
    capture.events()
}

#[test]
fn request_keeps_the_configuration_that_it_read() {
    let mut server_config = ServerConfig::default();
    server_config.response_header_data_classes.insert(REQUEST_ID, PUBLIC);
    server_config.log_response_bodies = Some(json_bodies());
    let mut client_config = ClientConfig::default();
    client_config.response_header_data_classes.insert(REQUEST_ID, PUBLIC);
    client_config.log_response_bodies = Some(json_bodies());

    let updated = (
        events_of_update_before_the_response(
            |sink| server(sink).config(&server_config),
            |handle| handle.update(&ServerConfig::default()),
        ),
        events_of_update_before_the_response(
            |sink| client(sink).config(&client_config),
            |handle| handle.update(&ClientConfig::default()),
        ),
    );

    assert_eq!(
        updated,
        (
            request_events(|sink| server(sink).config(&server_config)),
            request_events(|sink| client(sink).config(&client_config)),
        )
    );
}

#[test]
fn layer_its_clones_their_services_and_the_handle_share_one_configuration() {
    let mut config = ServerConfig::default();
    config.log_request_bodies = Some(json_bodies());
    let (sink, capture) = common::tagging_capture_sink();
    let (layer, handle) = server(sink).config_handle();
    let from_clone = layer
        .clone()
        .request_header_data_classes([(REQUEST_ID, PUBLIC)])
        .layer(Echoing(StatusCode::OK));
    let from_layer = layer.layer(Echoing(StatusCode::OK));

    read_to_end(&from_layer, json_with_headers());
    handle.update(&config);
    read_to_end(&from_clone, json_with_headers());

    assert_eq!(
        capture.events(),
        [
            request_events(|sink| server(sink).request_header_data_classes([(REQUEST_ID, PUBLIC)])),
            request_events(|sink| server(sink).config(&config)),
        ]
        .concat()
    );
}

#[test]
fn second_config_handle_updates_the_same_configuration() {
    let mut config = ServerConfig::default();
    config.request_header_data_classes.insert(REQUEST_ID, PUBLIC);
    let (sink, capture) = common::tagging_capture_sink();
    let (layer, _first) = server(sink).config_handle();
    let service = layer.layer(Echoing(StatusCode::OK));
    let (_layer, second) = layer.config_handle();

    second.update(&config);
    read_to_end(&service, json_with_headers());

    assert_eq!(capture.events(), request_events(|sink| server(sink).config(&config)));
}

#[test]
fn clone_of_a_layer_without_a_handle_does_not_change_the_layer() {
    let (sink, capture) = common::tagging_capture_sink();
    let layer = server(sink);
    let service = layer.layer(Echoing(StatusCode::OK));
    let _clone = layer.clone().request_header_data_classes([(REQUEST_ID, PUBLIC)]);

    read_to_end(&service, json_with_headers());
    read_to_end(&layer.layer(Echoing(StatusCode::OK)), json_with_headers());

    assert_eq!(capture.events(), [request_events(server), request_events(server)].concat());
}

#[test]
fn update_keeps_the_route_resolver_and_the_body_size_limit() {
    let mut config = ServerConfig::default();
    config.route_parameter_data_classes.insert("book".to_owned(), PUBLIC);
    config.log_request_bodies = Some(json_bodies());
    let resolving = |sink: Sink| server(sink).route_resolver(Route::resolver()).body_size_limit(4);

    assert_eq!(
        events_around_update(resolving, |handle| handle.update(&config)),
        [
            request_events(resolving),
            request_events(|sink| {
                resolving(sink)
                    .route_parameter_data_classes([("book", PUBLIC)])
                    .log_request_bodies(common::media_types(&["application/json"]), PUBLIC)
            }),
        ]
        .concat()
    );
}

#[test]
fn config_handle_debug_output_names_its_type() {
    let (_, handle) = server(Sink::noop()).config_handle();

    assert_eq!(
        format!("{handle:?}"),
        "http_telemetry::config::ConfigHandle<http_telemetry::server::layer::Server> { .. }"
    );
}

#[cfg(feature = "serde")]
mod json {
    use std::collections::HashMap;

    use common::{CLIENT_COMPLETE, CLIENT_ERROR, COMPLETE, ERROR, SECRET};

    use super::*;

    fn names(events: &[Captured]) -> Vec<&'static str> {
        events.iter().map(|event| event.name).collect()
    }

    #[test]
    fn server_layer_from_json_emits_the_events_of_the_same_method_calls() {
        let config: ServerConfig = serde_json::from_str(
            r#"{
                "excluded_paths": ["/health/"],
                "request_header_data_classes": { "x-request-id": "test/public" },
                "response_header_data_classes": { "x-request-id": "test/public" },
                "log_request_bodies": { "media_types": ["application/json"], "data_class": "test/public" },
                "log_response_bodies": { "media_types": ["application/json"], "data_class": "test/secret" },
                "log_exception_messages": true
            }"#,
        )
        .unwrap();
        let expected = events_of(|sink| {
            server(sink)
                .excluded_paths([BasePath::from_static("/health/")])
                .request_header_data_classes([(REQUEST_ID, PUBLIC)])
                .response_header_data_classes([(REQUEST_ID, PUBLIC)])
                .log_request_bodies(common::media_types(&["application/json"]), PUBLIC)
                .log_response_bodies(common::media_types(&["application/json"]), SECRET)
                .log_exception_messages(true)
        });

        let actual = events_of(|sink| server(sink).config(&config));

        assert_eq!((names(&actual), actual), (vec![COMPLETE, ERROR], expected));
    }

    #[test]
    fn client_layer_from_json_emits_the_events_of_the_same_method_calls() {
        let config: ClientConfig = serde_json::from_str(
            r#"{
                "request_header_data_classes": { "x-request-id": "test/public" },
                "response_header_data_classes": { "x-request-id": "test/public" },
                "log_request_bodies": { "media_types": ["application/json"], "data_class": "test/public" },
                "log_response_bodies": { "media_types": ["application/json"], "data_class": "test/secret" },
                "log_exception_messages": true
            }"#,
        )
        .unwrap();
        let expected = events_of(|sink| {
            client(sink)
                .request_header_data_classes([(REQUEST_ID, PUBLIC)])
                .response_header_data_classes([(REQUEST_ID, PUBLIC)])
                .log_request_bodies(common::media_types(&["application/json"]), PUBLIC)
                .log_response_bodies(common::media_types(&["application/json"]), SECRET)
                .log_exception_messages(true)
        });

        let actual = events_of(|sink| client(sink).config(&config));

        assert_eq!(
            (names(&actual), actual),
            (vec![CLIENT_COMPLETE, CLIENT_COMPLETE, CLIENT_ERROR], expected)
        );
    }

    #[test]
    fn field_that_json_does_not_name_keeps_the_option_of_a_new_layer() {
        let server_config: ServerConfig = serde_json::from_str("{}").unwrap();
        let client_config: ClientConfig = serde_json::from_str("{}").unwrap();

        let configured = (
            events_of(|sink| server(sink).config(&server_config)),
            events_of(|sink| client(sink).config(&client_config)),
        );

        assert_eq!(configured, (events_of(server), events_of(client)));
    }

    #[test]
    fn invalid_header_and_media_type_values_fail() {
        let errors = [
            r#"{"request_header_data_classes": {"x request id": "test/public"}}"#,
            r#"{"request_header_data_classes": {"x-request-id": "public"}}"#,
            r#"{"request_header_data_classes": ["x-request-id"]}"#,
            r#"{"log_request_bodies": {"media_types": ["json"], "data_class": "test/public"}}"#,
            r#"{"log_request_bodies": {"media_types": [1], "data_class": "test/public"}}"#,
        ]
        .map(|json| serde_json::from_str::<ServerConfig>(json).unwrap_err().to_string());

        assert_eq!(
            errors,
            [
                "'x request id' is not a header name at line 1 column 63",
                "expecting taxonomy/name format at line 1 column 57",
                "invalid type: sequence, expected a map from header names to data classes at line 1 column 32",
                "'json' is not a media type at line 1 column 47",
                "invalid type: integer `1`, expected a string at line 1 column 41",
            ]
        );
    }

    #[test]
    fn last_entry_for_a_header_applies_in_any_letter_case() {
        let data_classes = [
            r#"{"request_header_data_classes": {"X-Request-Id": "test/secret", "x-request-id": "test/public"}}"#,
            r#"{"request_header_data_classes": {"x-request-id": "test/public", "X-REQUEST-ID": "test/secret"}}"#,
        ]
        .map(|json| serde_json::from_str::<ServerConfig>(json).unwrap().request_header_data_classes);

        assert_eq!(
            data_classes,
            [HashMap::from([(REQUEST_ID, PUBLIC)]), HashMap::from([(REQUEST_ID, SECRET)])]
        );
    }

    #[test]
    fn configuration_written_as_json_reads_back_unchanged() {
        let mut server_config = ServerConfig::default();
        server_config.excluded_paths.push(BasePath::from_static("/health/"));
        server_config.route_parameter_data_classes.insert("book".to_owned(), PUBLIC);
        server_config.request_header_data_classes.insert(REQUEST_ID, PUBLIC);
        server_config.response_header_data_classes.insert(RETRY_AFTER, SECRET);
        server_config.log_request_bodies = Some(BodyLoggingConfig::new(common::media_types(&["application/json"]), PUBLIC));
        server_config.log_response_bodies = Some(BodyLoggingConfig::new([MediaType::new("text/plain").unwrap()], SECRET));
        server_config.log_exception_messages = true;
        let mut client_config = ClientConfig::default();
        client_config.request_header_data_classes.insert(REQUEST_ID, PUBLIC);
        client_config.response_header_data_classes.insert(RETRY_AFTER, SECRET);
        client_config.log_request_bodies = Some(BodyLoggingConfig::new(common::media_types(&["application/json"]), PUBLIC));
        client_config.log_response_bodies = Some(BodyLoggingConfig::new([MediaType::new("text/plain").unwrap()], SECRET));
        client_config.log_exception_messages = true;

        let read_back = (
            serde_json::from_str::<ServerConfig>(&serde_json::to_string(&server_config).unwrap()).unwrap(),
            serde_json::from_str::<ClientConfig>(&serde_json::to_string(&client_config).unwrap()).unwrap(),
        );

        assert_eq!(read_back, (server_config, client_config));
    }
}
