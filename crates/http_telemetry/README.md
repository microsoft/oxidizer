<div align="center">
 <img src="https://raw.githubusercontent.com/microsoft/oxidizer/refs/heads/main/logo.svg" alt="Http Telemetry Logo" width="96">

# Http Telemetry

[![crate.io](https://img.shields.io/crates/v/http_telemetry.svg)](https://crates.io/crates/http_telemetry)
[![docs.rs](https://docs.rs/http_telemetry/badge.svg)](https://docs.rs/http_telemetry)
[![MSRV](https://img.shields.io/crates/msrv/http_telemetry)](https://crates.io/crates/http_telemetry)
[![CI](https://github.com/microsoft/oxidizer/actions/workflows/anvil-pr.yml/badge.svg)](https://github.com/microsoft/oxidizer/actions/workflows/anvil-pr.yml)
[![Coverage](https://codecov.io/gh/microsoft/oxidizer/graph/badge.svg?token=FCUG0EL5TI)](https://codecov.io/gh/microsoft/oxidizer)
[![License](https://img.shields.io/badge/license-MIT-blue.svg)](https://github.com/microsoft/oxidizer/blob/main/LICENSE)
<a href="https://github.com/microsoft/oxidizer"><img src="https://raw.githubusercontent.com/microsoft/oxidizer/refs/heads/main/logo.svg" alt="This crate was developed as part of the Oxidizer project" width="20"></a>

</div>

Automatic telemetry collection for incoming and outgoing HTTP requests.

The crate produces telemetry about HTTP requests in the form of [`observed`][__link0] events. A layer
builds the [`Telemetry`][__link1] middleware around a service ([`layered::Layer`][__link2]), and
`(layer, handler).into_service()` wraps the handler in the middleware.

On a server, [`Telemetry::server`][__link3] returns the layer, and the handler is the application. If
the tuple has other layers, put this layer first, so that the middleware also produces
telemetry about the requests that another layer responds to.

```rust
use http_extensions::{HttpBodyBuilder, HttpError, HttpRequest, HttpResponse};
use http_telemetry::Telemetry;
use layered::{Execute, Stack};
use observed::Sink;

let layer = Telemetry::server(sink);
let handler = Execute::new(move |_request: HttpRequest| {
    let response = HttpResponse::new(body_builder.empty());
    async move { Ok::<_, HttpError>(response) }
});

let service = (layer, handler).into_service();
```

On a client, [`Telemetry::client`][__link4] returns the layer, and the handler sends the request. A layer
with [`report_total_duration(true)`][__link5] reports a request
with all its retries. Put such a layer outside retries and hedging, and a second layer inside
them, so that the events also cover each request that is sent, retries and hedged requests
included.

```rust
use http_extensions::{HttpBodyBuilder, HttpError, HttpRequest, HttpResponse};
use http_telemetry::Telemetry;
use layered::{Execute, Stack};
use observed::Sink;

let total = Telemetry::client(sink.clone()).report_total_duration(true);
let per_request = Telemetry::client(sink);
let handler = Execute::new(move |_request: HttpRequest| {
    let response = HttpResponse::new(body_builder.empty());
    async move { Ok::<_, HttpError>(response) }
});

let service = (total, per_request, handler).into_service();
```

## Server

### Server events

When a request ends, the middleware emits one of these events to an [`observed::Sink`][__link6], except
in the cases listed under
[When the server middleware emits no event](#when-the-server-middleware-emits-no-event).
[When a request ends](#when-a-request-ends) describes the end of a request whose response has a
body.

|Event|Severity|Message|When|
|-----|--------|-------|----|
|`http.server.request.complete`|Info|`HTTP server request completed`|The handler returned a response, with any status, and the response body ended.|
|`http.server.request.error`|Error|`HTTP server request failed`|The handler or the response body returned an error or panicked.|
|`http.server.request.abandoned`|Warn|`HTTP server request abandoned`|The caller dropped the request future before the handler returned, or the server dropped the response body before its end.|

Each event has the [attributes](#metric-httpserverrequestduration) of the metric
`http.server.request.duration`, and these fields:

|Field|Type|Description|Examples|Presence|
|-----|----|-----------|--------|--------|
|`http.server.request.duration`|double|HTTP request duration in seconds.|`0.012`|Always|
|`http.request.method_original`|string|The method as the client sent it.|`PURGE`|If `http.request.method` is `_OTHER`.|
|`url.path`|string|The path of the request URI, without the query, redacted by the redactor of each processor. If the request matches a route of the [resolver][__link7], the value of each parameter is redacted according to the [configured data class][__link8] of its parameter, else according to [`Uri::DATA_CLASS`][__link9]. The text between the values is written as is if it is the text of the template of the route, else redacted according to `Uri::DATA_CLASS`, as for what the wildcard of `/static/**` matched. If the request matches no route, the whole path is redacted according to `Uri::DATA_CLASS`.|`/books/1`|If the request URI has a path.|
|`http.route.parameter.<name>`|string|The value of a [configured route parameter][__link10], percent-encoded as in the request, redacted according to its data class.|`1`|If the request matches a route that has the parameter.|
|`exception.message`|string|The message of the error that the handler or the response body returned.|`the review has no text`|If the handler or the response body returned an error, and the layer was built with [`log_exception_messages(true)`][__link11].|
|`http.request.header.<name>`|string|The value of a [configured request header][__link12], redacted according to its data class. The values of repeated header lines are joined with `, `, and bytes that are not valid UTF-8 become `�`.|`0f3a9c`|If the request has the header.|
|`http.response.header.<name>`|string|The value of a [configured response header][__link13], as for a request header.|`120`|If the response has the header.|
|`http.request.body.content`|string|The start of the request body, up to the [size limit][__link14], as text, redacted according to the [data class of the request bodies][__link15]. If it reaches the limit, an incomplete character at its end is left out. Bytes that are not valid UTF-8 become `�`. It holds only the bytes that the handler read, unless the body is in memory. See [Bodies](#bodies).|`{"stars":5}`|If the [media types of the request bodies][__link16] cover the `Content-Type` of the request.|
|`http.response.body.content`|string|The start of the response body, up to the [size limit][__link17], as text, redacted according to the [data class of the response bodies][__link18]. If it reaches the limit, an incomplete character at its end is left out. Bytes that are not valid UTF-8 become `�`. For a response without content, the text is empty before redaction. See [Bodies](#bodies).|`{"book":"1"}`|If the [media types of the response bodies][__link19] cover the `Content-Type` of the response.|

The middleware does not redact `exception.message`, so the logs can contain personal data from
the message of an error.

### Server metrics

#### Metric: `http.server.request.duration`

|Name|Instrument Type|Unit (UCUM)|Description|
|----|---------------|-----------|-----------|
|`http.server.request.duration`|Histogram|`s`|Duration of HTTP server requests.|

Its bucket boundaries are 0.005, 0.01, 0.025, 0.05, 0.075, 0.1, 0.25, 0.5, 0.75, 1, 2.5, 5, 7.5 and
10 seconds, as the OpenTelemetry HTTP metrics conventions give.

|Attribute|Type|Description|Examples|Presence|
|---------|----|-----------|--------|--------|
|`http.request.method`|string|HTTP request method. `_OTHER` for any method other than `CONNECT`, `DELETE`, `GET`, `HEAD`, `OPTIONS`, `PATCH`, `POST`, `PUT` and `TRACE`.|`GET`; `POST`; `_OTHER`|Always|
|`url.scheme`|string|The scheme of the request URI. `_OTHER` for a scheme other than `http` and `https`.|`http`; `https`; `_OTHER`|If the request URI has a scheme.|
|`network.protocol.name`|string|The protocol of the request.|`http`|Always|
|`network.protocol.version`|string|Version of the HTTP protocol. `_OTHER` for a version other than 1.0, 1.1, 2 and 3.|`1.1`; `2`|Always|
|`server.address`|string|Host of the server, from the request URI, else from the `Host` header. An IPv6 address keeps its brackets.|`example.com`; `[2001:db8::1]`|If the request URI or the `Host` header names a host.|
|`server.port`|int|Port of the server, from the request URI, else 80 for `http` and 443 for `https`. A request URI without a host takes the port from the `Host` header.|`443`; `8080`|If the port is known.|
|`http.route`|string|The template of the route that the request matches.|`/books/{book}`|If the layer has a [resolver][__link20] and the request matches one of its routes.|
|`http.response.status_code`|int|HTTP response status code.|`200`|If the handler returned a response.|
|`error.type`|string|Describes a class of error the request ended with. An error of the handler or of the response body gives the labels of the error and its sources, joined with dots: the label of each [`HttpError`][__link21] and the kind of each I/O error. A panic of the handler or of the response body gives `panic`. A request future or a response body that is dropped before its end gives `abandoned`. Else, a status from 500 to 599 gives the status code.|`validation`; `io.connection_refused`; `panic`; `503`; `abandoned`|If the request ended with an error, a panic or a drop, or with a status from 500 to 599.|

`server.address` and `server.port` come from the request, so a client that sends new host names
creates new metric series.

The middleware matches each request to a route of its resolver, with the method and the path of
the request. The query does not take part. Give the middleware a resolver with the same routes
as the application, so that both match a request to the same route.

#### Metric: `http.server.active_requests`

|Name|Instrument Type|Unit (UCUM)|Description|
|----|---------------|-----------|-----------|
|`http.server.active_requests`|`UpDownCounter`|`{request}`|Number of active HTTP server requests.|

|Attribute|Type|Description|Examples|Presence|
|---------|----|-----------|--------|--------|
|`http.request.method`|string|HTTP request method, as for `http.server.request.duration`.|`GET`; `POST`; `_OTHER`|Always|
|`url.scheme`|string|The scheme of the request URI, as for `http.server.request.duration`.|`http`; `https`; `_OTHER`|If the request URI has a scheme.|

The middleware adds `1` when it starts a request, before it calls the handler. It adds `-1` when
the request ends, after the event of the request. Each change is also the event
`http.server.active_requests` at Debug, with the message `Active HTTP server requests changed`,
the change under the key `http.server.active_requests`, and the attributes of the metric.

The counter stays one too high when the middleware cannot add the `-1`: if the request future or
the response body is dropped while its thread panics, or if a processor panics while the
middleware emits.

### When a request ends

The middleware wraps the response body, and the request ends when the body ends. The body ends
when one of these occurs:

* A poll of the body returns no frame.
* A poll returns trailers.
* A poll returns data, and then [`is_end_stream`][__link22] of the body
  returns `true`.
* The server drops the body while `is_end_stream` returns `true`.
* Over HTTP/1.0 or HTTP/1.1, and without a `Transfer-Encoding` header, the server drops the body
  after the length that the response declares with a `Content-Length` header, else the exact size
  hint of the body.

These responses have no content, so the middleware does not wrap their body, and their request
ends when the handler returns:

* A response whose body returns `true` from `is_end_stream` when the handler returns.
* A response to `HEAD`.
* A response to `CONNECT` with a status from 200 to 299.
* A response with a status from 100 to 199, 204 or 304.

### Bodies

[`log_request_bodies`][__link23] and [`log_response_bodies`][__link24] set the list of
media types of a direction and the data class of its bodies. The middleware logs no body of a
direction while its list is empty, which is the default. If the list is not empty, the middleware
always logs a body whose `Content-Type` is one of these types:

* A `text` type, such as `text/plain` or `text/csv`.
* An `application` type whose subtype ends with `+json` or `+xml`, such as
  `application/problem+json`.

The media types in the list add more types, such as `application/json`. The list cannot remove
the types above. So with only `application/json` in the list, the middleware also logs
`text/csv` and `application/soap+xml` bodies. ASCII case and the parameters of a `Content-Type`
do not matter.

Each processor redacts a logged body with its own redactor, according to the data class given for
its direction. So one processor can log the text of a body, and another processor can erase it.
The middleware does not log a body whose `Content-Encoding` names a coding other than
`identity`, because the text of compressed bytes cannot be read. To log the bodies that the
server layer of `http_compression` compresses or decompresses, put this layer after that layer
in the tuple. To log the response bodies that its client layer decompresses, put this layer
before that layer.

The middleware copies the bytes of a logged request body while the handler reads the body, so
the events show the bytes that the handler read before the request ended. The middleware does
not read a request body by itself, so it does not delay the handler. A request body whose bytes
are already in memory is copied when the request arrives, also if the handler does not read it.

The server middleware copies the bytes of a logged response body while the server reads the
body, so the error and abandoned events show the bytes that the server read before the request
ended.

The client middleware copies the bytes of a logged response body while the caller reads the
body. It emits the complete event when the caller drops the body, and the event shows the bytes
that the caller read. The duration still ends when the handler returns. An error of the body,
or a drop before its end, does not change the complete event. A response body whose bytes are
already in memory, or that is at its end, is copied when the handler returns, and the event
comes then. Methods that read a whole body, such as
[`HttpBody::into_bytes`][__link25], drop it at its end.

The middleware copies the bytes of a streamed body into room that it takes from a
[`GlobalPool`][__link26] when the first bytes arrive. All layers share the pool.
The room holds the whole size limit, so a length that the other side declares does not decide how
much memory the middleware uses. The middleware gives the room back when it drops the buffer. The
pool keeps the memory that it hands out until the process ends, so it holds room for as many
bodies as were once logged at the same time.

### When the server middleware emits no event

* The URI path of the request matches one of the
  [`excluded_paths`][__link27]. The request is also left out of both metrics.
* The request future or the response body is dropped while its thread panics.
* There is no destination interested in processing the event further.

## Client

A client request ends when the handler returns. The middleware does not read the response body.
If it logs the response body, it wraps the body and emits the complete event when the caller
drops the body. See [Bodies](#bodies).

In [`fetch`][__link28], a custom pipeline emits request events only if it stacks the layer of
`PipelineContext::telemetry_layer()`.

### Client events

When a request ends, the middleware emits one of these events to an [`observed::Sink`][__link29], except
in the cases listed under
[When the client middleware emits no event](#when-the-client-middleware-emits-no-event). A
layer emits the events without `total` in their names. With
[`report_total_duration(true)`][__link30], it emits the total
events instead, which report a request with all its retries if the layer is outside retries and
hedging.

|Event|Severity|Message|When|
|-----|--------|-------|----|
|`http.client.request.complete`|Info|`HTTP client request completed`|The handler returned a response with a status below 400 or above 599. See [Bodies](#bodies) for a logged response body.|
|`http.client.request.complete`|Warn|`HTTP client request completed`|The handler returned a response with a status from 400 to 599. See [Bodies](#bodies) for a logged response body.|
|`http.client.request.error`|Error|`HTTP client request failed`|The handler returned an error or panicked.|
|`http.client.request.abandoned`|Warn|`HTTP client request abandoned`|The caller dropped the request future before the handler returned.|
|`http.client.request.total.complete`|Info|`HTTP client request with all its retries completed`|As `http.client.request.complete` at Info, for a request with all its retries.|
|`http.client.request.total.complete`|Error|`HTTP client request with all its retries completed`|As `http.client.request.complete` at Warn, for a request with all its retries.|
|`http.client.request.total.error`|Error|`HTTP client request with all its retries failed`|As `http.client.request.error`, for a request with all its retries.|
|`http.client.request.total.abandoned`|Warn|`HTTP client request with all its retries abandoned`|As `http.client.request.abandoned`, for a request with all its retries.|

Each event has the [attributes](#metric-httpclientrequestduration) of its metric,
`http.client.request.duration` or `http.client.request.total_duration`, and these fields:

|Field|Type|Description|Examples|Presence|
|-----|----|-----------|--------|--------|
|`http.client.request.duration`|double|HTTP request duration in seconds.|`0.012`|In the events other than the total events.|
|`http.client.request.total_duration`|double|HTTP request duration in seconds.|`0.012`|In the total events.|
|`http.request.method_original`|string|The method of the request.|`PURGE`|If `http.request.method` is `_OTHER`.|
|`url.full`|string|The URI of the request, without the port 80 of `http` and the port 443 of `https`. The scheme, the host, the port and the path of the [base URI][__link31] are written as is. The path and the query after them are redacted by the redactor of each processor. Each part of a [templated][__link32] path is redacted according to its data class. A path without a template is redacted as a whole with its query, according to [`Uri::DATA_CLASS`][__link33].|`https://example.com/api/v1/books/1`|If the request URI has a valid [origin][__link34] (a scheme, a host, an optional valid port, and no userinfo).|
|`exception.message`|string|The message of the error that the handler returned.|`the review has no text`|If the handler returned an error, and the layer was built with [`log_exception_messages(true)`][__link35].|
|`http.request.header.<name>`|string|The value of a [configured request header][__link36], as on the server.|`0f3a9c`|If the request has the header when it reaches the layer.|
|`http.response.header.<name>`|string|The value of a [configured response header][__link37], as on the server.|`120`|If the handler returned a response with the header.|
|`http.request.body.content`|string|The start of the request body, as on the server.|`{"stars":5}`|If the [media types of the request bodies][__link38] cover the `Content-Type` of the request.|
|`http.response.body.content`|string|The start of the response body, up to the size limit, as text, as on the server. It holds only the bytes that the caller read before it dropped the body, unless the body is in memory. See [Bodies](#bodies).|`{"book":"1"}`|In the complete events, if the [media types of the response bodies][__link39] cover the `Content-Type` of the response.|

The middleware does not redact `exception.message`, so the logs can contain personal data from
the message of an error.

A layer inside retries or hedging reports each request that is sent. If a timeout cuts such a
request, or another hedged request responds first, the request is dropped, so its event is
`http.client.request.abandoned` at Warn. A log processor can skip that event by its name.

### Client metrics

#### Metric: `http.client.request.duration`

|Name|Instrument Type|Unit (UCUM)|Description|
|----|---------------|-----------|-----------|
|`http.client.request.duration`|Histogram|`s`|Duration of HTTP client requests.|

Its bucket boundaries are 0.005, 0.01, 0.025, 0.05, 0.075, 0.1, 0.25, 0.5, 0.75, 1, 2.5, 5, 7.5 and
10 seconds, as for `http.server.request.duration`.

|Attribute|Type|Description|Examples|Presence|
|---------|----|-----------|--------|--------|
|`http.request.method`|string|HTTP request method. `_OTHER` for any method other than `CONNECT`, `DELETE`, `GET`, `HEAD`, `OPTIONS`, `PATCH`, `POST`, `PUT` and `TRACE`.|`GET`; `POST`; `_OTHER`|Always|
|`url.scheme`|string|The scheme of the request URI. `_OTHER` if the URI has no scheme.|`http`; `https`; `ftp`; `_OTHER`|Always|
|`server.address`|string|Host of the request URI. An IPv6 address keeps its brackets.|`example.com`; `[2001:db8::1]`|If the request URI has a host.|
|`server.port`|int|Port of the request URI, else 80 for `http` and 443 for `https`.|`443`; `8080`|If the request URI has a host, and the port is known.|
|`url.template`|string|The template of the request URI: the [`UriTemplateLabel`][__link40] of the request, else the label or the template of its [templated][__link41] path, else `unknown`.|`/books/{book}`; `get_book`; `unknown`|Always|
|`network.protocol.name`|string|The protocol of the response.|`http`|If the handler returned a response.|
|`network.protocol.version`|string|Version of the HTTP protocol of the response. `_OTHER` for a version other than 1.0, 1.1, 2 and 3.|`1.1`; `2`|If the handler returned a response.|
|`http.response.status_code`|int|HTTP response status code.|`200`; `503`|If the handler returned a response.|
|`error.type`|string|Describes a class of error the request ended with. An error of the handler gives the labels of the error and its sources, joined with dots: the label of each [`HttpError`][__link42] and the kind of each I/O error, unless the layer has [its own function][__link43]. A panic of the handler gives `panic`. A request future that is dropped before the handler returned gives `abandoned`. A status never gives `error.type`.|`validation`; `io.connection_refused`; `panic`; `abandoned`|If the request ended with an error, a panic or a drop.|

The `url.template` of a request whose URI is given as text is `unknown`, because its path has no
template. To record a template, build the URI from a [templated][__link44] type, or
add a [`UriTemplateLabel`][__link45] to the extensions of the request.

#### Metric: `http.client.request.total_duration`

|Name|Instrument Type|Unit (UCUM)|Description|
|----|---------------|-----------|-----------|
|`http.client.request.total_duration`|Histogram|`s`|Total duration of HTTP client requests, including all retries and hedged requests.|

It has the attributes and the bucket boundaries of `http.client.request.duration`.

### When the client middleware emits no event

* The request future, or a response body that the middleware logs, is dropped while its thread
  panics.
* There is no destination interested in processing the event further.

## Panics

If the handler panics, or a response body on the server panics while the server reads a frame
from it, the middleware emits the error event and then resumes the panic with its payload. If a
processor panics while the middleware emits an event, the processor panic reaches the caller,
the processors after it do not get the event, and the middleware emits no later event of the
request. If this happens while the middleware reports a panic, the processor panic replaces that
panic.

## Enrichment with custom dimensions

To add a dimension to the events, call `execute` inside an `observed` enrichment scope. The
middleware reads the enrichment when `execute` is called, and adds it to the event, also when
the request ends on another task.

```rust
use http_extensions::{HttpBodyBuilder, HttpError, HttpRequest, HttpResponse};
use http_telemetry::Telemetry;
use layered::{Execute, Service, Stack};
use observed::enrichment::EnrichFutureExt;
use observed::{Enrichment, Sink};

#[derive(Enrichment)]
struct Region {
    #[dimension(log = "cloud.region", metric = "cloud.region")]
    #[unredacted]
    region: &'static str,
}

let service = (layer, handler).into_service();

let response = async { service.execute(request).await }
    .enrich(&sink, Region { region: "westus" })
    .await;
```

## Configuration from files

[`ServerConfig`][__link46] and [`ClientConfig`][__link47] hold the configuration of HTTP telemetry. Each field has the name of the layer
method that sets the same option. The method `config` of [`TelemetryLayer`][__link48] replaces the options of a layer with
the options of a configuration. The route resolver, the clock, the error labels, the body size limit and the value
of [`report_total_duration`][__link49] stay.

With the feature `serde`, a service can read the configuration from a file in any serde format. A field that the
file does not name keeps its default. A data class is written as `taxonomy/name`.

```rust
use http_telemetry::{ServerConfig, Telemetry};
use observed::Sink;

let config: ServerConfig = serde_json::from_str(
    r#"{
        "excluded_paths": ["/health/"],
        "request_header_data_classes": { "x-request-id": "example/public" },
        "log_request_bodies": { "media_types": ["application/json"], "data_class": "example/public" }
    }"#,
)
.expect("the text holds a valid configuration");
let layer = Telemetry::server(Sink::noop()).config(&config);
```

To change the configuration at runtime, without a restart, take the handle of the layer with
[`TelemetryLayer::config_handle`][__link50] when the service starts, and call [`ConfigHandle::update`][__link51] each time the
configuration changes. A request uses the configuration that was current when it started.

Below, a thread checks the configuration file once a second and calls `update` when the file changes. The example
`http_telemetry_config` runs the same steps and prints the events before and after a change of the file.

```rust
use std::time::Duration;
use std::{fs, thread};

use http_telemetry::{ServerConfig, Telemetry};
use observed::Sink;

let path = "http_telemetry.json";
let mut applied = fs::read_to_string(path).expect("the configuration file exists");
let config: ServerConfig =
    serde_json::from_str(&applied).expect("the file holds a valid configuration");
let (layer, handle) = Telemetry::server(Sink::noop())
    .config(&config)
    .config_handle();
// Build the services with `layer`.

thread::spawn(move || {
    loop {
        thread::sleep(Duration::from_secs(1));
        let Ok(text) = fs::read_to_string(path) else {
            continue;
        };
        if text != applied
            && let Ok(config) = serde_json::from_str::<ServerConfig>(&text)
        {
            handle.update(&config);
            applied = text;
        }
    }
});
```


<hr/>
<sub>
This crate was developed as part of <a href="https://github.com/microsoft/oxidizer">The Oxidizer Project</a>. Browse this crate's <a href="https://github.com/microsoft/oxidizer/tree/main/crates/http_telemetry">source code</a>.
</sub>

 [__cargo_doc2readme_dependencies_info]: ggGmYW0CYXZlMC43LjNhdIQborR2_k_xJd4bTcf2krrNPIcbP72Pw1UdRjkbim_eMDe2BBthYvRhcoQbHaOH8A5hR6sbqylrwxIb3uQbkRF8D0ISotUboX_fcjEird9hZIeCaGJ5dGVzYnVmZjAuMTYuMINpaHR0cC1ib2R5ZTEuMS4waWh0dHBfYm9keYJvaHR0cF9leHRlbnNpb25zZjAuMTcuMIJuaHR0cF90ZWxlbWV0cnllMC4zLjCCZ2xheWVyZWRmMC4zLjExgmhvYnNlcnZlZGYwLjMyLjCCbXRlbXBsYXRlZF91cmllMC44LjA
 [__link0]: https://crates.io/crates/observed/0.32.0
 [__link1]: https://docs.rs/http_telemetry/0.3.0/http_telemetry/?search=Telemetry
 [__link10]: https://docs.rs/http_telemetry/0.3.0/http_telemetry/?search=TelemetryLayer::route_parameter_data_classes
 [__link11]: https://docs.rs/http_telemetry/0.3.0/http_telemetry/?search=TelemetryLayer
 [__link12]: https://docs.rs/http_telemetry/0.3.0/http_telemetry/?search=TelemetryLayer
 [__link13]: https://docs.rs/http_telemetry/0.3.0/http_telemetry/?search=TelemetryLayer
 [__link14]: https://docs.rs/http_telemetry/0.3.0/http_telemetry/?search=TelemetryLayer
 [__link15]: https://docs.rs/http_telemetry/0.3.0/http_telemetry/?search=TelemetryLayer
 [__link16]: https://docs.rs/http_telemetry/0.3.0/http_telemetry/?search=TelemetryLayer
 [__link17]: https://docs.rs/http_telemetry/0.3.0/http_telemetry/?search=TelemetryLayer
 [__link18]: https://docs.rs/http_telemetry/0.3.0/http_telemetry/?search=TelemetryLayer
 [__link19]: https://docs.rs/http_telemetry/0.3.0/http_telemetry/?search=TelemetryLayer
 [__link2]: https://docs.rs/layered/0.3.11/layered/?search=Layer
 [__link20]: https://docs.rs/http_telemetry/0.3.0/http_telemetry/?search=TelemetryLayer::route_resolver
 [__link21]: https://docs.rs/http_extensions/0.17.0/http_extensions/?search=HttpError
 [__link22]: https://docs.rs/http-body/1.1.0/http_body/?search=Body::is_end_stream
 [__link23]: https://docs.rs/http_telemetry/0.3.0/http_telemetry/?search=TelemetryLayer
 [__link24]: https://docs.rs/http_telemetry/0.3.0/http_telemetry/?search=TelemetryLayer
 [__link25]: https://docs.rs/http_extensions/0.17.0/http_extensions/?search=HttpBody::into_bytes
 [__link26]: https://docs.rs/bytesbuf/0.16.0/bytesbuf/?search=mem::GlobalPool
 [__link27]: https://docs.rs/http_telemetry/0.3.0/http_telemetry/?search=TelemetryLayer::excluded_paths
 [__link28]: https://docs.rs/fetch
 [__link29]: https://docs.rs/observed/0.32.0/observed/?search=Sink
 [__link3]: https://docs.rs/http_telemetry/0.3.0/http_telemetry/?search=Telemetry::server
 [__link30]: https://docs.rs/http_telemetry/0.3.0/http_telemetry/?search=TelemetryLayer::report_total_duration
 [__link31]: https://docs.rs/templated_uri/0.8.0/templated_uri/?search=BaseUri
 [__link32]: https://docs.rs/templated_uri/0.8.0/templated_uri/?search=templated
 [__link33]: https://docs.rs/templated_uri/0.8.0/templated_uri/?search=Uri::DATA_CLASS
 [__link34]: https://docs.rs/templated_uri/0.8.0/templated_uri/?search=Origin
 [__link35]: https://docs.rs/http_telemetry/0.3.0/http_telemetry/?search=TelemetryLayer
 [__link36]: https://docs.rs/http_telemetry/0.3.0/http_telemetry/?search=TelemetryLayer
 [__link37]: https://docs.rs/http_telemetry/0.3.0/http_telemetry/?search=TelemetryLayer
 [__link38]: https://docs.rs/http_telemetry/0.3.0/http_telemetry/?search=TelemetryLayer
 [__link39]: https://docs.rs/http_telemetry/0.3.0/http_telemetry/?search=TelemetryLayer
 [__link4]: https://docs.rs/http_telemetry/0.3.0/http_telemetry/?search=Telemetry::client
 [__link40]: https://docs.rs/http_extensions/0.17.0/http_extensions/?search=UriTemplateLabel
 [__link41]: https://docs.rs/templated_uri/0.8.0/templated_uri/?search=templated
 [__link42]: https://docs.rs/http_extensions/0.17.0/http_extensions/?search=HttpError
 [__link43]: https://docs.rs/http_telemetry/0.3.0/http_telemetry/?search=TelemetryLayer::error_labels_with
 [__link44]: https://docs.rs/templated_uri/0.8.0/templated_uri/?search=templated
 [__link45]: https://docs.rs/http_extensions/0.17.0/http_extensions/?search=UriTemplateLabel
 [__link46]: https://docs.rs/http_telemetry/0.3.0/http_telemetry/?search=ServerConfig
 [__link47]: https://docs.rs/http_telemetry/0.3.0/http_telemetry/?search=ClientConfig
 [__link48]: https://docs.rs/http_telemetry/0.3.0/http_telemetry/?search=TelemetryLayer
 [__link49]: https://docs.rs/http_telemetry/0.3.0/http_telemetry/?search=TelemetryLayer::report_total_duration
 [__link5]: https://docs.rs/http_telemetry/0.3.0/http_telemetry/?search=TelemetryLayer::report_total_duration
 [__link50]: https://docs.rs/http_telemetry/0.3.0/http_telemetry/?search=TelemetryLayer::config_handle
 [__link51]: https://docs.rs/http_telemetry/0.3.0/http_telemetry/?search=ConfigHandle::update
 [__link6]: https://docs.rs/observed/0.32.0/observed/?search=Sink
 [__link7]: https://docs.rs/http_telemetry/0.3.0/http_telemetry/?search=TelemetryLayer::route_resolver
 [__link8]: https://docs.rs/http_telemetry/0.3.0/http_telemetry/?search=TelemetryLayer::route_parameter_data_classes
 [__link9]: https://docs.rs/templated_uri/0.8.0/templated_uri/?search=Uri::DATA_CLASS
