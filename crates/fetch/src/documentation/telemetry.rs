// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Telemetry emitted by the [`fetch`](crate) crate.
//!
//! `fetch` emits [request telemetry](#request-telemetry), [resilience telemetry](#resilience-telemetry),
//! and [connection telemetry](#connection-telemetry) as `observed` events through the sink in its
//! dependencies. A custom transport receives the same sink through
//! [`CustomContext::sink`](crate::custom::CustomContext::sink).
//!
//! # Client attributes
//!
//! Every client has runtime, transport, I/O subsystem and name attributes. Request events and
//! bundled connection events include them as fields. Related metrics record the same values as
//! attributes:
//!
//! | Key | Description | Sample value |
//! |-----|-------------|--------------|
//! | `fetch.runtime` | Identifies the async runtime the client is built for | `"arty"` (or `"tokio"`) |
//! | `fetch.transport` | Identifies the transport handler the client dispatches through | `"hyper"` |
//! | `fetch.io` | Identifies the I/O subsystem the client uses | `"mio"` (or `"tokio"`) |
//! | `http.client.name` | Identifies the client. [`HttpClientBuilder::name`](crate::HttpClientBuilder::name) sets it. The default is `"http_client"`. | `"crates_api_client"` |
//!
//! The bundled Tokio transport reports `"tokio"` for `fetch.runtime`, `"hyper"` for
//! `fetch.transport` and `"tokio"` for `fetch.io`. The bundled Arty transport reports `"arty"`,
//! `"hyper"` and `"mio"`. Fake clients report `"fake"` for all three values. Custom clients report
//! the values in [`TelemetryLabels`](crate::custom::TelemetryLabels) passed to
//! [`custom::create_builder`](crate::custom::create_builder). Transports receive all four
//! attributes in [`CustomContext`](crate::custom::CustomContext) for their own events.
//!
//! # Request telemetry
//!
//! `fetch` emits its request telemetry as the client events of
//! [`http_telemetry`](https://docs.rs/http_telemetry/latest/http_telemetry/), through the sink of its
//! deps. The [standard pipeline](crate::pipeline::StandardRequestPipeline) emits one event for each
//! request it sends, retries included, which records `http.client.request.duration`, and one total
//! event for each request with all its retries, which records `http.client.request.total_duration`.
//! Request durations are in seconds, like the connection durations. The
//! [client metrics](https://docs.rs/http_telemetry/latest/http_telemetry/#client-metrics) of
//! `http_telemetry` list the attributes and the bucket boundaries of both histograms.
//!
//! A custom pipeline emits request events only if it stacks the layer of
//! [`PipelineContext::telemetry_layer`](crate::pipeline::PipelineContext::telemetry_layer). A
//! minimal pipeline emits no request events.
//!
//! # Resilience telemetry
//!
//! The resilience layers emit the [events of `seatbelt`](https://docs.rs/seatbelt/latest/seatbelt/#telemetry), such as
//! `seatbelt.retry`, through the sink of the deps. A layer that a custom pipeline creates from
//! [`PipelineContext::resilience_context`](crate::pipeline::PipelineContext::resilience_context)
//! uses the same sink. The `resilience.pipeline.name` field of each event is the client name.
//!
//! # Connection telemetry
//!
//! The Hyper transport used by the bundled Tokio and Arty integrations emits these events for each
//! connection.
//!
//! | Event | Severity | Message | Emitted when | Metric |
//! |-------|----------|---------|--------------|--------|
//! | `http.client.connection.start` | Debug | `connecting to a remote endpoint` | The transport starts to connect to a server | none |
//! | `http.client.connection.success` | Info | `connected to server` | The connection is set up before the connect timeout | [`http.client.connection.setup.duration`](#httpclientconnectionsetupduration) |
//! | `http.client.connection.error` | Warn | `server connection failed` | The connection fails, or the connect timeout passes | [`http.client.connection.setup.duration`](#httpclientconnectionsetupduration) |
//! | `http.client.connection.abandoned` | Warn | `server connection abandoned` | The connection setup is dropped before its result, for example because an outer timeout passed | [`http.client.connection.setup.duration`](#httpclientconnectionsetupduration) |
//! | `http.client.connection.closed` | Debug | `connection closed` | A connection is closed (the underlying stream is dropped) | [`http.client.connection.duration`](#httpclientconnectionduration) |
//!
//! The Hyper transport does not emit `http.client.connection.abandoned` or
//! `http.client.connection.closed` events during panic unwinding.
//!
//! The events have these fields:
//!
//! | Field | Events | Description | Sample value |
//! |-------|--------|-------------|--------------|
//! | `server.address` | all | Hostname of the target server | `"api.example.com"` |
//! | `server.port` | all, if the port is known | Port number of the target server | `443` |
//! | `url.scheme` | all | URI scheme | `"https"` |
//! | `url.full` | start, success, error, abandoned | Base URI of the connection | `"https://api.example.com/"` |
//! | `network.protocol.version` | success, closed | Negotiated protocol version (`"2"` for HTTP/2, `"1"` for HTTP/1) | `"2"` |
//! | `error.type` | error, abandoned | Label classifying the failure, or `"abandoned"` | `"connect"` |
//! | `exception.message` | error | Text of the error | `"server connection timeout, endpoint: https://api.example.com/, connection timeout(s): 30"` |
//! | `http.client.connection.setup.duration` | success, error, abandoned | Seconds from the start of the connection to its result, or to the drop of the setup | `0.012` |
//! | `http.client.connection.duration` | closed | Seconds from the connection to the drop of its stream | `30.5` |
//!
//! Each event also has the [client attributes](#client-attributes).
//!
//! ---
//!
//! ## `http.client.connection.setup.duration`
//!
//! Measures name resolution and TCP connection setup. For HTTPS, it also measures the TLS
//! handshake. It records successful, failed and abandoned setups.
//!
//! Histogram boundaries in seconds: `0.005, 0.01, 0.025, 0.05, 0.075, 0.1, 0.25, 0.5, 0.75, 1.0, 2.5, 5.0, 7.5, 10.0, 25.0, 50.0`.
//!
//! ### Attributes
//!
//! | Attribute | Required | Description | Sample value |
//! |-----------|----------|-------------|--------------|
//! | `server.address` | always | Hostname of the target server | `"api.example.com"` |
//! | `server.port` | if the port is known | Port number of the target server | `443` |
//! | `url.scheme` | always | URI scheme | `"https"` |
//! | `network.protocol.version` | on success | Negotiated protocol version (`"2"` for HTTP/2, `"1"` for HTTP/1) | `"2"` |
//! | `error.type` | on failure or abandonment | Label classifying the failure, or `"abandoned"` | `"connect"` |
//!
//! ---
//!
//! ## `http.client.connection.duration`
//!
//! Measures a connection from successful establishment until the underlying stream is dropped.
//! Use it to inspect connection reuse and pool behavior.
//!
//! Histogram boundaries in seconds: `0.01, 0.02, 0.05, 0.1, 0.2, 0.5, 1.0, 2.0, 5.0, 10.0, 30.0, 60.0, 120.0, 300.0`.
//!
//! ### Attributes
//!
//! | Attribute | Required | Description | Sample value |
//! |-----------|----------|-------------|--------------|
//! | `server.address` | always | Hostname of the target server | `"api.example.com"` |
//! | `server.port` | always | Port number of the target server | `443` |
//! | `url.scheme` | always | URI scheme | `"https"` |
//! | `network.protocol.version` | always | Negotiated protocol version (`"2"` for HTTP/2, `"1"` for HTTP/1) | `"2"` |
//!
//! ---
//!
//! # Error labels
//!
//! The `error.type` attribute is a dot-separated label chain. It reads the error `source()` chain
//! from the outer error to the inner error:
//!
//! ```text
//! "request_hyper.connect.timed_out"
//!  ^^^^^^^^^^^^^^ ^^^^^^^ ^^^^^^^^^
//!  transport       phase   IO error kind
//! ```
//!
//! ## Examples
//!
//! | `error.type` | What happened |
//! |--------------|---------------|
//! | `request_hyper.connect.timed_out` | Name resolution, TCP connection, or TLS setup timed out |
//! | `request_hyper.connect.connection_refused` | Server refused the connection |
//! | `request_hyper.connect.other` | TLS or unclassified connection error |
//! | `scheme_not_allowed` | URI scheme rejected by the client policy or transport before network I/O |
//! | `compression_invalid` | Response body was malformed for its declared compression format |
//! | `compression_limit_exceeded` | A configured limit stopped further decompression |
//! | `compression_unsupported` | Response used a compression format that is not enabled |
//! | `abandoned` | Caller dropped the future, for example because of an outer timeout |
//! | `panic` | The inner handler panicked |
