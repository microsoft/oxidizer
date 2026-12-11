// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Builds the server middleware from the configuration file `http_telemetry_config.json`, sends two requests through
//! it, and prints the events that the middleware emits. Then it changes the file. A thread of the example watches the
//! file and gives each new configuration to the middleware, so the two requests that follow use it without a restart.
//!
//! The file names only the options that it changes. It logs the `x-request-id` header and the JSON bodies, and it
//! excludes the paths under `/health/`. So the events of `PUT /books/1` show the header and both bodies, and
//! `GET /health/live` emits no event. The changed file logs only the header and excludes no path, so the events of
//! `PUT /books/1` show only the header, and `GET /health/live` emits its events.
//!
//! Run the example with this command:
//! ```sh
//! cargo run -p http_telemetry --features serde --example http_telemetry_config
//! ```

#[path = "support/print.rs"]
mod print;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;
use std::{fs, thread};

use data_privacy::{DataClass, RedactionEngine};
use futures::executor::block_on;
use http::header::CONTENT_TYPE;
use http::{HeaderValue, Request};
use http_extensions::{HttpBodyBuilder, HttpError, HttpRequest, HttpResponse, Result};
use http_telemetry::{ConfigHandle, Server, ServerConfig, Telemetry};
use layered::{Execute, Service, Stack};
use observed::Sink;
use print::PrintProcessor;

/// The data class of the configuration file, whose values the printer shows unchanged.
const PUBLIC: DataClass = DataClass::new("example", "public");

fn main() {
    // The example changes a copy of the file, not the file in the repository.
    let folder = tempfile::tempdir().expect("the temporary folder is writable");
    let path = folder.path().join("http_telemetry_config.json");
    fs::write(&path, include_str!("http_telemetry_config.json")).expect("the temporary folder is writable");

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
    let text = fs::read_to_string(&path).expect("the example wrote the file");
    let config: ServerConfig = serde_json::from_str(&text).expect("the file holds a valid configuration");
    let (layer, handle) = Telemetry::server(sink).config(&config).config_handle();
    let service = (layer, handler).into_service();
    let updated = watch(path.clone(), text, handle);

    send_requests(&service, &body_builder);
    println!("The middleware emitted no event for GET /health/live, because the configuration excludes /health/.\n");

    fs::write(&path, r#"{ "request_header_data_classes": { "x-request-id": "example/public" } }"#)
        .expect("the temporary folder is writable");
    updated.recv().expect("the watcher gives the changed file to the middleware");
    println!("After the change of the file, which logs only the header and excludes no path:\n");
    send_requests(&service, &body_builder);
}

fn watch(path: PathBuf, mut applied: String, handle: ConfigHandle<Server>) -> Receiver<()> {
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        loop {
            thread::sleep(Duration::from_millis(50));
            // `main` deletes the folder of the file when it returns, and this thread can still run then.
            let Ok(text) = fs::read_to_string(&path) else {
                continue;
            };
            // A file that is only partly written is not valid JSON yet, so the watcher reads it again later.
            if text != applied
                && let Ok(config) = serde_json::from_str::<ServerConfig>(&text)
            {
                handle.update(&config);
                applied = text;
                if sender.send(()).is_err() {
                    return;
                }
            }
        }
    });
    receiver
}

fn send_requests(service: &impl Service<HttpRequest, Out = Result<HttpResponse>>, body_builder: &HttpBodyBuilder) {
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
    let response = block_on(service.execute(probe)).expect("the handler responds");
    block_on(response.into_body().into_bytes()).expect("the response body arrives");
}
