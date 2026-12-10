// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! The configuration of HTTP telemetry: `config` and the JSON form of the configuration types.

#![allow(clippy::unwrap_used, reason = "test code")]

mod common;

use std::error::Error;

use common::{Captured, Echoing, FAILING, Failing, PUBLIC, REQUEST_ID, client, read_to_end, server};
use http::header::RETRY_AFTER;
use http::{HeaderValue, StatusCode};
use http_extensions::HttpRequest;
use http_telemetry::{BodyLoggingConfig, ClientConfig, MediaType, ServerConfig, Telemetry, TelemetryLayer};
use layered::Layer;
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
    let (sink, capture) = common::capture_sink();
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
                .log_request_bodies(["application/json"], PUBLIC)
                .unwrap()
                .config(&server_config)
        }),
        events_of(|sink| {
            client(sink)
                .request_header_data_classes([(RETRY_AFTER, PUBLIC)])
                .log_response_bodies(["application/json"], PUBLIC)
                .unwrap()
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
    let bodies = BodyLoggingConfig::new([MediaType::new("application/json").unwrap()], PUBLIC);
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
                    .log_request_bodies(["application/json"], PUBLIC)
                    .unwrap()
                    .body_size_limit(4)
            }),
            events_of(|sink| {
                client(sink)
                    .error_labels_with(custom_labels)
                    .dimension("http.client.name", "books")
                    .report_total_duration(true)
                    .log_request_bodies(["application/json"], PUBLIC)
                    .unwrap()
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

#[cfg(feature = "serde")]
mod json {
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
                .log_request_bodies(["application/json"], PUBLIC)
                .unwrap()
                .log_response_bodies(["application/json"], SECRET)
                .unwrap()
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
                .log_request_bodies(["application/json"], PUBLIC)
                .unwrap()
                .log_response_bodies(["application/json"], SECRET)
                .unwrap()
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
    fn text_in_place_of_a_boolean_and_invalid_values_fail() {
        let errors = [
            r#"{"log_exception_messages": "true"}"#,
            r#"{"request_header_data_classes": {"x request id": "test/public"}}"#,
            r#"{"request_header_data_classes": {"x-request-id": "public"}}"#,
            r#"{"excluded_paths": ["health"]}"#,
            r#"{"route_parameter_data_classes": {"book": "public"}}"#,
            r#"{"log_request_bodies": {"media_types": ["json"], "data_class": "test/public"}}"#,
            r#"{"log_request_bodies": {"media_types": [1], "data_class": "test/public"}}"#,
        ]
        .map(|json| serde_json::from_str::<ServerConfig>(json).unwrap_err().to_string());

        assert_eq!(
            errors,
            [
                r#"invalid type: string "true", expected a boolean at line 1 column 33"#,
                "'x request id' is not a header name at line 1 column 64",
                "expecting taxonomy/name format at line 1 column 57",
                "path does not start with slash at line 1 column 29",
                "expecting taxonomy/name format at line 1 column 50",
                "'json' is not a media type at line 1 column 47",
                "invalid type: integer `1`, expected a string at line 1 column 41",
            ]
        );
    }

    #[test]
    fn configuration_written_as_json_reads_back_unchanged() {
        let mut server_config = ServerConfig::default();
        server_config.excluded_paths.push(BasePath::from_static("/health/"));
        server_config.route_parameter_data_classes.insert("book".to_owned(), PUBLIC);
        server_config.request_header_data_classes.insert(REQUEST_ID, PUBLIC);
        server_config.response_header_data_classes.insert(RETRY_AFTER, SECRET);
        server_config.log_request_bodies = Some(BodyLoggingConfig::new([MediaType::new("application/json").unwrap()], PUBLIC));
        server_config.log_response_bodies = Some(BodyLoggingConfig::new([MediaType::new("text/plain").unwrap()], SECRET));
        server_config.log_exception_messages = true;
        let mut client_config = ClientConfig::default();
        client_config.request_header_data_classes.insert(REQUEST_ID, PUBLIC);
        client_config.response_header_data_classes.insert(RETRY_AFTER, SECRET);
        client_config.log_request_bodies = Some(BodyLoggingConfig::new([MediaType::new("application/json").unwrap()], PUBLIC));
        client_config.log_response_bodies = Some(BodyLoggingConfig::new([MediaType::new("text/plain").unwrap()], SECRET));
        client_config.log_exception_messages = true;

        let read_back = (
            serde_json::from_str::<ServerConfig>(&serde_json::to_string(&server_config).unwrap()).unwrap(),
            serde_json::from_str::<ClientConfig>(&serde_json::to_string(&client_config).unwrap()).unwrap(),
        );

        assert_eq!(read_back, (server_config, client_config));
    }
}
