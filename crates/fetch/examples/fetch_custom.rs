// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Adds `EchoHandler` as a custom transport through [`fetch::custom::create_builder`]. The response
//! contains the request body without changes.

use arty::task::Context;
use bytesbuf::mem::{GlobalPool, OpaqueMemory};
use fetch::custom::{CustomDeps, Isolation, TelemetryLabels, create_builder};
use fetch::{HttpRequest, HttpResponse, HttpResponseBuilder};
use http::StatusCode;
use http_extensions::HttpBodyBuilder;
use layered::Service;
use observed::Sink;

#[arty::main]
async fn main(cx: Context) -> Result<(), ohno::AppError> {
    let deps = CustomDeps {
        clock: cx.clock().clone(),
        memory: OpaqueMemory::new(GlobalPool::new()),
        // An application passes its own sink. `Sink::noop()` drops every event.
        sink: Sink::noop(),
        extras: (),
    };

    let runtime_name = "arty";
    // The transport and I/O labels describe independent telemetry dimensions.
    let transport_name = "echo";
    let io_name = "echo";
    let client = create_builder(
        TelemetryLabels {
            runtime: runtime_name.into(),
            transport: transport_name.into(),
            io: io_name.into(),
        },
        |cx| EchoHandler {
            body_builder: cx.body_builder,
        },
        Isolation::Shared,
        deps,
    )
    .insecure_allow_http()
    .build();

    let payload = "Hello, transport handler!";
    let response = client.post("http://example.com/echo").text(payload).fetch_text().await?;

    println!("status: {}", response.status());
    let echoed = response.into_body();
    println!("echoed body: {echoed}");
    assert_eq!(echoed, payload);

    Ok(())
}

/// Returns the request body in the response.
struct EchoHandler {
    body_builder: HttpBodyBuilder,
}

impl Service<HttpRequest> for EchoHandler {
    type Out = http_extensions::Result<HttpResponse>;

    async fn execute(&self, input: HttpRequest) -> Self::Out {
        let echoed = input.into_body().into_bytes().await?;

        HttpResponseBuilder::new(&self.body_builder)
            .status(StatusCode::OK)
            .bytes(echoed)
            .build()
    }
}
