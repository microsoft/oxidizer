// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Builds the server middleware from a configuration in a JSON file, sends two requests through it, and prints the
//! events that the middleware emits.
//!
//! The file `http_telemetry_config.json` names only the options that it changes. It logs the `x-request-id` header and
//! the JSON bodies, and it excludes the paths under `/health/`. So the events of `PUT /books/1` show the header and
//! both bodies, and `GET /health/live` emits no event.
//!
//! Run the example with this command:
//! ```sh
//! cargo run -p http_telemetry --features serde --example http_telemetry_config
//! ```

#[path = "support/print.rs"]
mod print;

use std::sync::Arc;

use data_privacy::{DataClass, RedactionEngine};
use futures::executor::block_on;
use http::header::CONTENT_TYPE;
use http::{HeaderValue, Request};
use http_extensions::{HttpBodyBuilder, HttpError, HttpRequest, HttpResponse};
use http_telemetry::{ServerConfig, Telemetry};
use layered::{Execute, Service, Stack};
use observed::Sink;
use print::PrintProcessor;

/// The data class of the configuration file, whose values the printer shows unchanged.
const PUBLIC: DataClass = DataClass::new("example", "public");

fn main() {
    let config: ServerConfig =
        serde_json::from_str(include_str!("http_telemetry_config.json")).expect("the file holds a valid configuration");
    let sink = Sink::builder("config")
        .processors(vec![Arc::new(PrintProcessor(
            RedactionEngine::builder().suppress_redaction(PUBLIC).build(),
        ))])
        .build();
    let body_builder = HttpBodyBuilder::new_fake();

    let bodies = body_builder.clone();
    let handler = Execute::new(move |_request: HttpRequest| {
        let mut response = HttpResponse::new(bodies.text(r#"{"book":1,"title":"Dune"}"#));
        response
            .headers_mut()
            .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        async move { Ok::<_, HttpError>(response) }
    });
    let layer = Telemetry::server(sink).config(&config);
    let service = (layer, handler).into_service();

    println!("PUT /books/1");
    let update = Request::put("/books/1")
        .header("x-request-id", "req-1")
        .header(CONTENT_TYPE, "application/json")
        .body(body_builder.text(r#"{"title":"Dune"}"#))
        .expect("the example request is valid");
    let response = block_on(service.execute(update)).expect("the handler responds");
    let text = block_on(response.into_body().into_text()).expect("the response body is text");
    println!("The handler responded with the body {text}.\n");

    println!("GET /health/live");
    let probe = Request::get("/health/live")
        .body(body_builder.empty())
        .expect("the example request is valid");
    block_on(service.execute(probe)).expect("the handler responds");
    println!("The middleware emitted no event, because the configuration excludes /health/.");
}
