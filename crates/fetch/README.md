<div align="center">
 <img src="https://media.githubusercontent.com/media/microsoft/oxidizer/refs/heads/main/crates/fetch/logo.png" alt="Fetch Logo" width="96">

# Fetch

[![crate.io](https://img.shields.io/crates/v/fetch.svg)](https://crates.io/crates/fetch)
[![docs.rs](https://docs.rs/fetch/badge.svg)](https://docs.rs/fetch)
[![MSRV](https://img.shields.io/crates/msrv/fetch)](https://crates.io/crates/fetch)
[![CI](https://github.com/microsoft/oxidizer/actions/workflows/anvil-pr.yml/badge.svg)](https://github.com/microsoft/oxidizer/actions/workflows/anvil-pr.yml)
[![Coverage](https://codecov.io/gh/microsoft/oxidizer/graph/badge.svg?token=FCUG0EL5TI)](https://codecov.io/gh/microsoft/oxidizer)
[![License](https://img.shields.io/badge/license-MIT-blue.svg)](https://github.com/microsoft/oxidizer/blob/main/LICENSE)
<a href="https://github.com/microsoft/oxidizer"><img src="https://raw.githubusercontent.com/microsoft/oxidizer/refs/heads/main/logo.svg" alt="This crate was developed as part of the Oxidizer project" width="20"></a>

</div>

A fast, safe HTTP client that works across runtimes and transports.

```rust
let response = client.get("https://example.com").fetch().await?;
assert!(response.status().is_success());
```

[`HttpClient`][__link0] supports different async runtimes and transports. It includes secure defaults,
resilience, telemetry, and test utilities.

## Why a new HTTP client?

`fetch` includes the features that services commonly need:

* Secure TLS validation, retries, circuit breaking, hedging, and telemetry through `observed` events.
* Fake responses through the `test-util` feature.
* A request pipeline that supports custom logging, metrics, retries, and other handlers.
* Memory pooling and zero-copy operations for large responses.

`fetch` does not require one runtime, I/O implementation, or HTTP transport. A transport handler
performs I/O at the end of the request pipeline. Resilience, telemetry, routing, logging, and
retries run above that handler.

* Tokio and Arty each have a bundled transport. The Arty integration does not require
  `fetch`’s `tokio` feature or a running Tokio compatibility runtime. Shared transport or TLS
  dependencies can still include Tokio crates. A custom transport can support another async
  runtime and I/O implementation.
* A transport implements [`RequestHandler`][__link1]. It can use the bundled hyper transport, a custom
  client, or another client such as [`reqwest`][__link2].

A library can use `fetch` while the application selects the runtime and transport. See the
[`custom`][__link3] module and [`custom::create_builder`][__link4] for an example.

### How does it compare to `reqwest`?

Both `fetch` and [`reqwest`][__link5] use
[`hyper`][__link6] by default. `fetch` also includes resilience and supports
custom runtimes and transports. A custom transport can use `reqwest` while the rest of the
`fetch` pipeline stays unchanged.

|Feature|`fetch`|`reqwest`|
|-------|-------|---------|
|Runtime support|Tokio, Arty, and custom runtimes|Tokio on native targets; browser implementation on `wasm32`|
|Custom transport or I/O|Built in|Not supported|
|TLS/HTTPS|rustls or native-tls|rustls or native-tls|
|Resilience|Retries and circuit breaking are enabled by default; hedging is built in and optional|Built-in retries; circuit breaking and hedging require external middleware|
|JSON support|Built in|Built in|
|Testing tools|Built in|Requires custom or external tools|
|Request logs and metrics|Built-in `observed` events|Requires custom middleware|
|Connection logs and metrics|Built-in `observed` events|Requires custom integration|
|Advanced HTTP client features [^1]|Not supported yet [^2]|Available through optional features|
|Request pipeline|Built in|Requires custom or external tools|
|Zero-copy buffers|Built in|Partial support through `Bytes`|
|Linux support|Full support|Full support|

[^1]: Advanced HTTP client features include file uploads, cookies, proxies, and redirects.

[^2]: Future versions can add the missing cookies, redirects, and forms features.

 > 
 > **Note**: `fetch` uses methods such as `get()`, `post()`, and `fetch()`, which are similar to
 > `reqwest` methods.

## Getting Started

`fetch` ships bundled integrations for Tokio and Arty. Other runtimes can use a custom transport
through the [`custom`][__link7] module.

### Tokio

```rust
use fetch::{HttpClient, HttpError};

#[tokio::main]
async fn main() -> Result<(), HttpError> {
    // Create a client with the bundled Tokio transport.
    let client: HttpClient = HttpClient::new_tokio();

    // Return an error for a `4xx` or `5xx` status, then read the body as text.
    let body: String = client.get("https://example.com").fetch_text_body().await?;

    println!("response: {body}");

    Ok(())
}
```

`HttpClient::new_tokio` is for examples and demos. It creates an instance-local memory pool
and disables telemetry. Production services should create application-owned dependencies with
`TokioDeps::new` and pass them to `HttpClient::builder_tokio`.

### Arty

The bundled Arty transport does not require `fetch`’s `tokio` feature, a running Tokio
runtime, or Arty’s Tokio compatibility runtime. Shared transport or TLS dependencies can
still resolve Tokio crates, including the `native-tls` adapter. Enable the `arty` feature and
a TLS backend described in [TLS Support](#tls-support).

Add Arty as a direct application dependency, for example with `cargo add arty`. If the
application disables Arty’s default features, it must enable Arty’s `macros` feature for the
`#[arty::main]` attribute below. Then create a client from the task context:

```rust
use arty::task::Context;
use fetch::HttpClient;
use ohno::AppError;

#[arty::main]
async fn main(cx: Context) -> Result<(), AppError> {
    let client = HttpClient::new_arty(&cx);
    let response = client.get("https://example.com").fetch().await?;
    println!("status: {}", response.status());
    Ok(())
}
```

The getting-started program uses `ohno::AppError` as its application-level error. Enable
`ohno`’s `app-err` feature in the application dependency.

`HttpClient::new_arty(&context)` is for examples and demos. It creates an instance-local memory
pool and disables this client’s Fetch and Hyper telemetry. Its sink is also offered when the
client first initializes Mio. The first successful initialization selects the Mio driver sink
for the whole Arty runtime. Applications that need driver diagnostics should initialize Mio
with their application sink before creating a demo client.

Production services should provide application-owned memory and telemetry through
`ArtyDeps::from_context`, then call `HttpClient::builder_arty`:

```rust
use arty::task::Context;
use bytesbuf::mem::OpaqueMemory;
use fetch::HttpClient;
use fetch::arty::ArtyDeps;
use observed::Sink;

fn build_client(context: &Context, memory: impl Into<OpaqueMemory>, sink: Sink) -> HttpClient {
    let deps = ArtyDeps::from_context(context, memory, sink);
    HttpClient::builder_arty(deps).build()
}
```

A client built on an Arty worker uses that worker’s connection-pool slots. Relocation to
another active worker in the same Arty runtime uses the destination worker’s slots. Cloning a
client does not move it to another worker.

## Making Requests

Use methods such as [`HttpClient::get`][__link8] and [`HttpClient::post`][__link9] for common requests. Each method
returns a builder for request-specific configuration.

### GET Requests

```rust
// Send a GET request.
let response: HttpResponse = client.get("https://www.example.com").fetch().await?;

```

### POST Requests

```rust
// Send a POST request with a text body.
let response = client
    .post("https://httpbin.org/post")
    .text("the exact body that is sent")
    .fetch()
    .await?;

```

### Other request methods

The client has methods such as [`HttpClient::put`][__link10] and [`HttpClient::delete`][__link11]. Use
[`HttpClient::request`][__link12] for another HTTP method:

```rust
// Send a PATCH request.
let response = client
    .request(Method::PATCH, "https://api.example.com/items/42")
    .fetch()
    .await?;
```

A request can include headers, an HTTP version, and a body:

```rust
let response = client
    .post("https://api.example.com/upload")
    // Add HTTP headers.
    .header(header::AUTHORIZATION, "Bearer token123")
    .header(header::CONTENT_TYPE, "application/json")
    // Select the HTTP version.
    .version(Version::HTTP_2)
    .text("{\"name\": \"document.pdf\"}")
    .fetch()
    .await?;
```

These methods return [`HttpRequestBuilder`][__link13], which configures and sends the request.

### Reuse a base URI

Use [`HttpClientBuilder::base_uri`][__link14] to set one [`BaseUri`][__link15] for all requests.

The client base URI overrides a base URI in a request.

```rust
let client = builder
    .base_uri(BaseUri::from_static("https://example.com/api/v1/")) // The trailing slash is required.
    .build();

// This request uses `https://example.com/api/v1/foo/bar`.
let response = client.get("/foo/bar").fetch().await?;
```

## Handling Responses

[`HttpRequestBuilder::fetch`][__link16] returns an [`HttpResponse`][__link17] with the body, status code, headers,
and extensions. `HttpResponse` is a type alias for [`Response<HttpBody>`][__link18].

A response supports these operations:

* [`HttpResponse::ensure_success`][__link19] returns an error if the status is not `2xx`.
* [`HttpResponse::status`][__link20] returns the HTTP status.
* [`HttpResponse::headers`][__link21] returns the response headers.
* [`HttpResponse::into_body`][__link22] returns the response body.
* [`HttpBody::into_text`][__link23] and [`HttpBody::into_bytes`][__link24] convert the body.
* [`HttpBody::into_json`][__link25] converts the body when the `json` feature is enabled.

```rust
// Send a GET request.
let mut response: HttpResponse = client.get("https://www.example.com").fetch().await?;

// Return an error if the status is not successful.
response = response.ensure_success()?;

// Read the headers.
println!("Headers: {}", response.headers().len());

// Consume the response and return its body.
let body: HttpBody = response.into_body();

// Read the body as text.
let text: String = body.into_text().await?;

println!("Response body: {}", text);
```

### Specialized Fetch Methods

These methods fetch a response and convert its body:

* [`fetch_text`][__link26] returns a string.
* [`fetch_bytes`][__link27] returns a `BytesView`.
* [`fetch_json`][__link28] returns owned JSON and requires `json`.
* [`fetch_json_ref`][__link29] returns zero-copy JSON and
  requires `json`.

Each method returns [`Response<T>`][__link30]. The response retains its status, headers, and extensions.

```rust
// Return the response with a text body.
let response = client
    .get("https://api.example.com/users")
    .fetch_text()
    .await?;

// Read response metadata before the body.
println!("Status: {}", response.status());
println!("Content-Type: {:?}", response.headers().get("content-type"));

// Return an error for an unsuccessful status, then extract the body.
let text: String = response.ensure_success()?.into_body();

```

### Body-Only Shortcuts

The `_body` variants call [`ensure_success`][__link31], discard the
response metadata, and return the converted body.

* [`fetch_text_body`][__link32] returns a `String`.
* [`fetch_bytes_body`][__link33] returns a `BytesView`.
* [`fetch_json_body`][__link34] returns an owned value and
  requires `json`.

```rust
// Fetch the response, require a successful status, and return the text body.
let text: String = client
    .get("https://api.example.com/users")
    .fetch_text_body()
    .await?;
println!("body: {text}");
```

## Typed HTTP Headers

[`HttpRequestBuilder::headers_mut`][__link35], [`HttpRequest`][__link36], and [`HttpResponse`][__link37] expose standard
`http` header maps, so they integrate directly with `http_headers` when `http_headers` enables
`http` and the required header features (for example `headers-authorization`,
`headers-user-agent`, `headers-location`, `headers-etag`, and `headers-set-cookie`).

The round-trip example below uses `FakeHandler` and `HttpClient::new_fake`, which require
enabling the `test-util` feature on `fetch` (`fetch/test-util`). That feature is needed only
for the fake transport setup, not for typed-header support itself.

```rust
use fetch::fake::FakeHandler;
use fetch::{HttpClient, HttpResponseBuilder};
use http::StatusCode;
use http_headers::headers::{
    Authorization, AuthorizationOwned, Bearer, ETag, ETagOwned, Location, LocationOwned,
    SetCookie, SetCookieOwned, UserAgent, UserAgentOwned,
};
use http_headers::sink::FieldSinkExt;

let handler = FakeHandler::from_fn(|request| {
    // Decode typed headers from the incoming request, distinguishing malformed
    // headers from absent ones.
    let bearer = Authorization::<Bearer>::view(&request)
        .expect("decode Authorization header")
        .expect("missing Authorization header");
    let ua = UserAgent::view(&request)
        .expect("decode User-Agent header")
        .expect("missing User-Agent header");
    assert_eq!(bearer.token(), b"t0ken");
    assert_eq!(
        ua.to_str().expect("decode User-Agent text"),
        "fetch-demo/1.0"
    );

    let mut response = HttpResponseBuilder::new_fake().status(StatusCode::CREATED);
    if let Some(headers) = response.headers_mut() {
        let mut first = SetCookieOwned::new();
        first
            .push_str("session=abc; Path=/; HttpOnly; Secure")
            .expect("valid cookie");
        let mut second = SetCookieOwned::new();
        second.push_str("theme=dark; Path=/").expect("valid cookie");

        headers
            .set_location(LocationOwned::try_from("/items/7").expect("valid location"))
            .expect("set location")
            .set_etag(ETagOwned::strong("v1").expect("valid etag"))
            .expect("set etag")
            .append_set_cookie(first)
            .expect("append first cookie")
            .append_set_cookie(second)
            .expect("append second cookie");
    }
    response.build()
});

let client = HttpClient::new_fake(handler);
let mut req = client.post("https://api.example.com/items");
if let Some(headers) = req.headers_mut() {
    Authorization::<Bearer>::insert(headers, AuthorizationOwned::bearer("t0ken")?)?;
    UserAgent::insert(headers, UserAgentOwned::try_from("fetch-demo/1.0")?)?;
}

let response = req.fetch().await?;
assert_eq!(
    Location::view(&response)?.expect("location").to_str()?,
    "/items/7"
);
assert_eq!(ETag::view(&response)?.expect("etag").opaque_tag(), b"v1");
assert_eq!(
    SetCookie::view(&response)?.expect("cookies").iter().count(),
    2
);
```

Malformed header values return `http_headers::DecodeError`:

```rust
use http::header::ETAG;
use http::{HeaderMap, HeaderValue};
use http_headers::headers::ETag;

let mut invalid = HeaderMap::new();
invalid.insert(ETAG, HeaderValue::from_static("unquoted"));
assert!(ETag::view(&invalid).is_err());
```

## URL Handling

The HTTP client uses [`templated_uri`][__link38] for URLs. [`Uri`][__link39] supports dynamic path segments and
query parameters through templates.

Templates follow [RFC 6570][__link40] level 3. [`Uri`][__link41] and
string types also support URLs without typed templates. Such a request has no URL template.

The request telemetry records the URL template as `url.template`. A request without a URL
template records `unknown`.

This example creates a [`Uri`][__link42] with a templated path:

```rust
use templated_uri::{BaseUri, EscapedString, PathAndQueryTemplate, Uri, templated};

#[templated(template = "/users/{user_id}/", unredacted)]
#[derive(Clone)]
struct UserPath {
    user_id: EscapedString, // EscapedString escapes the value for use in URIs.
}

let user_path = UserPath {
    user_id: EscapedString::from_static("12345"),
};

client
    .get(
        Uri::default()
            .with_base(BaseUri::from_static("https://api.example.com"))
            .with_path_and_query(user_path),
    )
    .fetch_text()
    .await?;

```

### Classification in URLs

`templated_uri` uses `data_privacy` to classify URL paths and queries. The `classified` attribute
lets a [`PathAndQueryTemplate`][__link43] use classified
`data_privacy` types.

```rust
use data_privacy::Sensitive;
use templated_uri::{EscapedString, PathAndQueryTemplate, templated};

#[templated(template = "/{org_id}/user/{user_id}")]
struct UserPath {
    #[unredacted]
    org_id: u32,
    user_id: Sensitive<EscapedString>,
}
```

## JSON Support

The `json` feature supports these operations:

* [`HttpRequestBuilder::json`][__link44] serializes a Rust type as JSON.
* [`HttpRequestBuilder::fetch_json`][__link45] deserializes into an
  owned Rust type. The value can outlive the response. It can cross thread boundaries if its
  type implements `Send`.
* [`HttpRequestBuilder::fetch_json_ref`][__link46] returns
  [`Json<T>`][__link47]. It can borrow strings and byte arrays from the response buffer.
* [`HttpBody::into_json`][__link48] converts a response body into JSON.

### Owned JSON with `fetch_json`

Use `fetch_json` for owned data. It deserializes JSON directly into the target type:

```rust
// Define a type with owned data.
#[derive(Serialize, Deserialize)]
struct Person {
    id: u32,
    name: String,
}

let person = Person {
    id: 1,
    name: "Alice Johnson".to_owned(),
};

// Send and receive owned JSON.
let response: Response<Person> = client
    .put("https://api.company.com/people")
    .json(&person)
    .fetch_json::<Person>()
    .await?;

// Read the response metadata.
let response = response.ensure_success()?;

// Extract the deserialized value.
let person: Person = response.into_body();

println!("Person retrieved, name: {}", person.name);

```

[`fetch_json_body`][__link49] fetches the response, requires a
successful status, and returns the owned value.

### Zero-Copy JSON with `fetch_json_ref`

Pair `fetch_json_ref` with borrowed string fields such as `Cow<'a, str>`. [`Json<T>`][__link50]
borrows from the response buffer. Prefer `Cow<'a, str>` over `&'a str`. `Cow` uses an owned value
when an escaped JSON string cannot be borrowed.

```rust
// Define a type that can borrow string data.
#[derive(Serialize, Deserialize)]
struct Person<'a> {
    id: u32,
    #[serde(borrow)]
    name: Cow<'a, str>,
}

let person = Person {
    id: 1,
    name: "Alice Johnson".into(),
};

// Send and receive zero-copy JSON.
let response: Response<Json<Person>> = client
    .put("https://api.company.com/people")
    .json(&person)
    .fetch_json_ref::<Person>()
    .await?;

// Read the response metadata.
let response = response.ensure_success()?;

// Extract the JSON wrapper.
let mut json_body: Json<Person> = response.into_body();

// Parse the JSON data using zero-copy deserialization.
// The parsed Person borrows string data from the underlying buffer.
let person: Person = json_body.read()?;

println!("Person retrieved, name: {}", person.name);

```

Borrowed fields reduce heap allocations and copies. The parsed value cannot outlive the response
buffer.

## Request Pipeline

Each request passes through a sequence of [`RequestHandler`][__link51] implementations.

A handler can:

* Modify the request before the next handler receives it.
* Return a response without calling the next handler, for example to serve a cached response.
* Process the response from the next handler.
* Add logging, metrics, or other shared behavior.

The transport handler is the final [`RequestHandler`][__link52]. It performs I/O and returns a response.
`fetch` supplies the resilience, telemetry, routing, and logging layers above it. The transport
can use the bundled hyper implementation, custom runtime and I/O code, or another client such
as [`reqwest`][__link53]. See [`custom`][__link54] and [`custom::create_builder`][__link55] for a
custom transport.

### Built-in Pipeline Types

The client supports three pipeline types:

#### Standard Pipeline

The standard pipeline is the default. The outermost handler processes the request first and the
response last.

See [`StandardRequestPipeline`][__link56] and
[`HttpClientBuilder::standard_pipeline`][__link57].

#### Custom Pipeline

A custom pipeline contains the handlers that its factory returns. See
[`HttpClientBuilder::custom_pipeline`][__link58].

#### Minimal Pipeline

The minimal pipeline contains only [`Dispatch`][__link59]. `Dispatch` passes
each request to the transport.

```rust
// Create a client with only the dispatch handler.
let minimal_client = builder.minimal_pipeline().build();

// Wrap the client with custom processing.
let wrapped_client = MyHttpWrapper::new(minimal_client);
```

Use this pipeline when another component supplies all middleware.

### Creating Custom Handlers

See [`RequestHandler`][__link60] to implement request or response processing.

## Testing with the HTTP Client

Enable `test-util` to return fake responses without network I/O.

A fake client can:

* Return different HTTP responses.
* Exercise retry and error handling.
* Keep tests deterministic by avoiding network calls.
* Reproduce cases that are difficult to produce with a service.

`HttpClient::new_fake` creates a client from predefined responses or a
[`FakeHandler`][__link61]:

```rust

// Always return a 200 response.
let client = HttpClient::new_fake(StatusCode::OK);

// Return a sequence of responses without bodies.
let client = HttpClient::new_fake(vec![StatusCode::OK, StatusCode::INTERNAL_SERVER_ERROR]);

// Create a fake response.
let response = HttpResponseBuilder::new_fake()
    .status(StatusCode::INTERNAL_SERVER_ERROR)
    .text("fake text")
    .build()
    .expect("always succeeds");

// Always return the same response.
let client = HttpClient::new_fake(response);

// Use a synchronous or asynchronous custom handler.
let fake_handler = FakeHandler::from_fn(|req| {
    println!("Fake handler called for request, url: {}", req.uri());

    HttpResponseBuilder::new_fake()
        .status(StatusCode::INTERNAL_SERVER_ERROR)
        .text("fake text")
        .build()
});

// Create a client that uses the custom handler.
let client = HttpClient::new_fake(fake_handler);
```

## Memory management with `BytesView`

`fetch` uses [`BytesView`][__link62] for request and response bodies. It provides:

* Memory pooling.
* Reduced copying.
* A single view over multiple chunks.
* Zero-copy operations when the data layout permits them.
* Compatibility with the [`bytes`][__link63] crate.

[`BytesView`][__link64] implements [`Buf`][__link65]. Use [`BytesBuf`][__link66], which implements [`BufMut`][__link67], to build a
mutable body.

```rust
// Require a successful status and return the body as BytesView.
let mut body_bytes = client.get("https://example.com").fetch_bytes_body().await?;

// Use methods from bytes::Buf.
let length = body_bytes.remaining();

// Copy part of the body when required.
let mut buffer = vec![0; 10.min(length)];
if !body_bytes.is_empty() {
    body_bytes.copy_to_slice(&mut buffer);
}
```

This representation reduces memory use and copies for large bodies.

## Performance

Reuse clients, parse repeated URIs once, and keep binary data in [`BytesView`][__link68]:

```rust
// Create one client and reuse it.
let response = HttpResponseBuilder::new_fake()
    .bytes(bytesbuf::BytesView::copied_from_slice(
        b"binary data",
        &fetch::HttpBodyBuilder::new_fake(),
    ))
    .build()?;
let client = HttpClient::new_fake(response);

// Parse repeated URIs once.
let users_uri: Uri = "https://api.example.com/users".parse()?;
let items_uri: Uri = "https://api.example.com/items".parse()?;

// Keep binary data in BytesView.
let bytes = client.get(users_uri.clone()).fetch_bytes_body().await?;
process_binary_data(bytes);
```

Creating an [`HttpClient`][__link69] sets up connection pools and security configuration. Create one client
and share it across tasks. Parse repeated [`Uri`][__link70] values once. Converting [`BytesView`][__link71] to
`String` allocates and copies data, so keep binary or large bodies in [`BytesView`][__link72] when possible.

## Integration with the HTTP Ecosystem

`fetch` uses types from [`http`][__link73] and extensions from [`http_extensions`][__link74]. It re-exports common
types from both crates.

## Resilience

The [`seatbelt`][__link75] crate provides the built-in resilience layers.

Client handlers and seatbelt middleware implement [`Service`][__link76], so the
pipeline can combine them without an adapter.

The available patterns include:

* Retries with configurable backoff.
* Timeouts.
* Circuit breakers.

The [standard pipeline][__link77] configures these patterns by
default.

## TLS Support

The client supports two TLS backends:

* `rustls` is the default. It uses [`rustls`][__link78] with the
  [`aws-lc-rs`][__link79] crypto provider. The `tls` feature enables it.
* `native-tls` uses `SChannel` on Windows, Security Framework on `macOS`, and `OpenSSL` on
  Linux. It is selected when `native-tls` is enabled without `rustls`.

With `rustls`, [`rustls-platform-verifier`][__link80] uses the
platform trust store. It:

* Validates certificates against the operating system root `CAs`.
* Validates host names and certificate expiration.
* Applies TLS security policies.

Both bundled runtime integrations support each TLS backend:

```rust
use fetch::HttpClient;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let client = HttpClient::new_tokio();

    // Send an HTTPS request.
    let response = client.get("https://www.example.com").fetch_text().await?;

    Ok(())
}
```

Enable `tls` to use rustls with Tokio:

```toml
fetch = { version = "*", features = ["tls", "tokio"] }
```

Or use rustls with Arty:

```toml
fetch = { version = "*", features = ["tls", "arty"] }
```

This Arty configuration still resolves a direct Arty application dependency but requires
neither a running Tokio runtime nor Arty’s Tokio compatibility runtime. Shared dependencies
can still include Tokio crates.

Enable `native-tls` to use native TLS with Tokio:

```toml
fetch = { version = "*", features = ["native-tls", "tokio"] }
```

Or use native TLS with Arty:

```toml
fetch = { version = "*", features = ["native-tls", "arty"] }
```

The native-TLS adapter can resolve Tokio crates without requiring a running Tokio runtime or
Arty’s Tokio compatibility runtime.

If both TLS backends are enabled, rustls is the default. To select a backend for one client, use
`TlsOptions::builder_rustls()` when the `rustls` feature is enabled or
`TlsOptions::builder_native_tls()` when the `native-tls` feature is enabled.

## Automatic Response Decompression

Automatic response decompression is off by default. Enable the required `compression-*`
features, or enable `compression-all`. Then select the formats through
[`DecompressionOptions`][__link81]:

```rust
let client = builder.decompression(&[DecompressionFormat::Gzip]).build();
```

Requests list the formats in `Accept-Encoding`, with the most preferred format first. Before the
client returns a response that uses a selected format, it removes `Content-Encoding` and
`Content-Length`. It decodes the body lazily as the caller reads it. If the response uses a
format that was not selected, the client returns it without changes.

[`DecompressionFormat::ALL`][__link82] asks for everything the build can
decompress.

A malformed body fails when code reads it, not when the response arrives. This failure does not
trigger a retry. The client uses the `http_compression` defaults. The decompressed output limit
is 64 MiB. Each decompression stage accepts at most 1,024 concatenated streams. `fetch` does not
override these defaults.

[`DecompressionOptions`][__link83] sets limits for decompressed output and
compressed streams. Pass `None` to
[`max_output_len`][__link84] to remove the output limit.
The limits also apply to streamed bodies. Exceeding a limit returns the
`compression_limit_exceeded` error label.

[`response_body_options`][__link85] separately limits memory
used to buffer a body. Its default limit is 2 GiB.

For server-side compression and decompression, use the
[`http_compression`][__link86] crate directly.

## Features

Enable optional features in `Cargo.toml`:

```toml
[dependencies]
fetch = { version = "*", features = ["json", "tokio", "tls", "compression-gzip"] }
```

* `tokio` enables the Tokio runtime integration. Combine it with `rustls`, `native-tls`, or the
  `tls` alias to provide `HttpClient::builder_tokio`,
  `HttpClient::builder_tokio_with_options`, and related APIs. The bundled transport requires a
  TLS feature even when the client permits HTTP.

* `arty` enables the Arty runtime integration. It requires no running Tokio runtime or Arty
  Tokio compatibility runtime, but shared transport or TLS dependencies can still include
  Tokio crates. Combining `arty` with a TLS backend exposes `HttpClient::builder_arty`,
  `HttpClient::new_arty`, and the `arty` module. The bundled transport requires a TLS backend
  even when the client permits plain HTTP.

* `json` enables JSON serialization and deserialization. It provides methods such as
  `HttpRequestBuilder::json` and `HttpRequestBuilder::fetch_json`.

* `tls` enables HTTPS through `rustls` and the `aws-lc-rs` crypto provider. It is an alias for
  `rustls`.

* `rustls` enables the default TLS backend with `aws-lc-rs`.

* `native-tls` enables `SChannel` on Windows, Security Framework on `macOS`, and `OpenSSL` on
  Linux. If both TLS backends are enabled, `rustls` is the default. Use
  `TlsOptions::builder_native_tls()` to select native TLS.

* `test-util` provides fake responses and client behavior for tests without network I/O.

The `compression-*` features select formats for
[automatic response decompression](#automatic-response-decompression). They are off by default.
A build without them links no compression implementation. Enabling a feature makes its format
available. The client does not decompress a response until
[`DecompressionOptions::formats`][__link87]
selects it and the client applies the options with
[`decompression`][__link88].

* `compression-gzip` links `gzip` compression (RFC 1952) and adds
  [`DecompressionFormat::Gzip`][__link89]. The legacy `x-gzip` token also
  selects it.

* `compression-deflate` links `deflate` compression and adds
  [`DecompressionFormat::Deflate`][__link90]. Despite the token, the HTTP
  `deflate` format is zlib-wrapped DEFLATE (RFC 1950), not raw DEFLATE (RFC 1951).

* `compression-brotli` links Brotli compression (`br`, RFC 7932) and adds
  [`DecompressionFormat::Brotli`][__link91].

* `compression-zstd` links Zstandard compression (`zstd`, RFC 8878) and adds
  [`DecompressionFormat::Zstd`][__link92].

* `compression-all` enables all four compression features. Use
  [`DecompressionFormat::ALL`][__link93] to request decompression with all of them.

 > 
 > **Note**: Enable `tokio` or `arty` together with `tls` (or `native-tls`) for HTTPS with a bundled transport. Enable `json` for JSON APIs.


<hr/>
<sub>
This crate was developed as part of <a href="https://github.com/microsoft/oxidizer">The Oxidizer Project</a>. Browse this crate's <a href="https://github.com/microsoft/oxidizer/tree/main/crates/fetch">source code</a>.
</sub>

 [__cargo_doc2readme_dependencies_info]: ggGmYW0CYXZlMC43LjNhdIQbPTp3K12xoq0biX-aGTYyb3AbSoAMzPxstf0bSr3SkQYGI9thYvRhcoQbqCgW_KmbHksb4VF-X-e5j6sb2MK2Sxr22JAbKykXZRgBXchhZIOCZWZldGNoZjAuMjMuMoJvaHR0cF9leHRlbnNpb25zZjAuMTcuMoJtdGVtcGxhdGVkX3VyaWUwLjguMQ
 [__link0]: https://docs.rs/fetch/0.23.2/fetch/?search=HttpClient
 [__link1]: https://docs.rs/http_extensions/0.17.2/http_extensions/?search=RequestHandler
 [__link10]: https://docs.rs/fetch/0.23.2/fetch/?search=HttpClient::put
 [__link11]: https://docs.rs/fetch/0.23.2/fetch/?search=HttpClient::delete
 [__link12]: https://docs.rs/fetch/0.23.2/fetch/?search=HttpClient::request
 [__link13]: https://docs.rs/http_extensions/0.17.2/http_extensions/?search=HttpRequestBuilder
 [__link14]: https://docs.rs/fetch/0.23.2/fetch/?search=HttpClientBuilder::base_uri
 [__link15]: https://docs.rs/templated_uri/0.8.1/templated_uri/?search=BaseUri
 [__link16]: https://docs.rs/http_extensions/0.17.2/http_extensions/?search=HttpRequestBuilder::fetch
 [__link17]: https://docs.rs/http_extensions/0.17.2/http_extensions/?search=HttpResponse
 [__link18]: https://docs.rs/fetch/0.23.2/fetch/?search=http::Response
 [__link19]: https://docs.rs/http_extensions/0.17.2/http_extensions/?search=HttpResponse::ensure_success
 [__link2]: https://docs.rs/reqwest/
 [__link20]: https://docs.rs/http_extensions/0.17.2/http_extensions/?search=HttpResponse::status
 [__link21]: https://docs.rs/http_extensions/0.17.2/http_extensions/?search=HttpResponse::headers
 [__link22]: https://docs.rs/http_extensions/0.17.2/http_extensions/?search=HttpResponse::into_body
 [__link23]: https://docs.rs/http_extensions/0.17.2/http_extensions/?search=HttpBody::into_text
 [__link24]: https://docs.rs/http_extensions/0.17.2/http_extensions/?search=HttpBody::into_bytes
 [__link25]: https://docs.rs/http_extensions/0.17.2/http_extensions/?search=HttpBody::into_json
 [__link26]: https://docs.rs/fetch/0.23.2/fetch/?search=HttpRequestBuilder::fetch_text
 [__link27]: https://docs.rs/fetch/0.23.2/fetch/?search=HttpRequestBuilder::fetch_bytes
 [__link28]: https://docs.rs/fetch/0.23.2/fetch/?search=HttpRequestBuilder::fetch_json
 [__link29]: https://docs.rs/fetch/0.23.2/fetch/?search=HttpRequestBuilder::fetch_json_ref
 [__link3]: https://docs.rs/fetch/0.23.2/fetch/custom/index.html
 [__link30]: https://docs.rs/fetch/0.23.2/fetch/?search=http::Response
 [__link31]: https://docs.rs/fetch/0.23.2/fetch/?search=HttpResponse::ensure_success
 [__link32]: https://docs.rs/fetch/0.23.2/fetch/?search=HttpRequestBuilder::fetch_text_body
 [__link33]: https://docs.rs/fetch/0.23.2/fetch/?search=HttpRequestBuilder::fetch_bytes_body
 [__link34]: https://docs.rs/fetch/0.23.2/fetch/?search=HttpRequestBuilder::fetch_json_body
 [__link35]: https://docs.rs/http_extensions/0.17.2/http_extensions/?search=HttpRequestBuilder::headers_mut
 [__link36]: https://docs.rs/http_extensions/0.17.2/http_extensions/?search=HttpRequest
 [__link37]: https://docs.rs/http_extensions/0.17.2/http_extensions/?search=HttpResponse
 [__link38]: https://docs.rs/templated_uri/latest/templated_uri/
 [__link39]: https://docs.rs/templated_uri/0.8.1/templated_uri/?search=Uri
 [__link4]: https://docs.rs/fetch/0.23.2/fetch/?search=custom::create_builder
 [__link40]: https://datatracker.ietf.org/doc/html/rfc6570
 [__link41]: https://docs.rs/templated_uri/0.8.1/templated_uri/?search=Uri
 [__link42]: https://docs.rs/templated_uri/0.8.1/templated_uri/?search=Uri
 [__link43]: https://docs.rs/templated_uri/latest/templated_uri/trait.PathAndQueryTemplate.html
 [__link44]: https://docs.rs/fetch/0.23.2/fetch/?search=HttpRequestBuilder::json
 [__link45]: https://docs.rs/fetch/0.23.2/fetch/?search=HttpRequestBuilder::fetch_json
 [__link46]: https://docs.rs/fetch/0.23.2/fetch/?search=HttpRequestBuilder::fetch_json_ref
 [__link47]: https://docs.rs/fetch/0.23.2/fetch/?search=Json
 [__link48]: https://docs.rs/fetch/0.23.2/fetch/?search=HttpBody::into_json
 [__link49]: https://docs.rs/fetch/0.23.2/fetch/?search=HttpRequestBuilder::fetch_json_body
 [__link5]: https://docs.rs/reqwest/
 [__link50]: https://docs.rs/fetch/0.23.2/fetch/?search=Json
 [__link51]: https://docs.rs/http_extensions/0.17.2/http_extensions/?search=RequestHandler
 [__link52]: https://docs.rs/http_extensions/0.17.2/http_extensions/?search=RequestHandler
 [__link53]: https://docs.rs/reqwest/
 [__link54]: https://docs.rs/fetch/0.23.2/fetch/custom/index.html
 [__link55]: https://docs.rs/fetch/0.23.2/fetch/?search=custom::create_builder
 [__link56]: https://docs.rs/fetch/0.23.2/fetch/?search=pipeline::StandardRequestPipeline
 [__link57]: https://docs.rs/fetch/0.23.2/fetch/?search=HttpClientBuilder::standard_pipeline
 [__link58]: https://docs.rs/fetch/0.23.2/fetch/?search=HttpClientBuilder::custom_pipeline
 [__link59]: https://docs.rs/fetch/0.23.2/fetch/?search=handlers::Dispatch
 [__link6]: https://docs.rs/hyper/
 [__link60]: https://docs.rs/http_extensions/0.17.2/http_extensions/?search=RequestHandler
 [__link61]: https://docs.rs/fetch/0.23.2/fetch/?search=fake::FakeHandler
 [__link62]: https://docs.rs/bytesbuf/latest/bytesbuf/struct.BytesView.html
 [__link63]: https://docs.rs/bytes
 [__link64]: https://docs.rs/bytesbuf/latest/bytesbuf/struct.BytesView.html
 [__link65]: https://docs.rs/bytes/latest/bytes/trait.Buf.html
 [__link66]: https://docs.rs/bytesbuf/latest/bytesbuf/struct.BytesBuf.html
 [__link67]: https://docs.rs/bytes/latest/bytes/trait.BufMut.html
 [__link68]: https://docs.rs/bytesbuf/latest/bytesbuf/struct.BytesView.html
 [__link69]: https://docs.rs/fetch/0.23.2/fetch/?search=HttpClient
 [__link7]: https://docs.rs/fetch/0.23.2/fetch/custom/index.html
 [__link70]: https://docs.rs/templated_uri/0.8.1/templated_uri/?search=Uri
 [__link71]: https://docs.rs/bytesbuf/latest/bytesbuf/struct.BytesView.html
 [__link72]: https://docs.rs/bytesbuf/latest/bytesbuf/struct.BytesView.html
 [__link73]: https://docs.rs/fetch/0.23.2/fetch/http/index.html
 [__link74]: https://docs.rs/http_extensions/latest/http_extensions/
 [__link75]: https://docs.rs/seatbelt/latest/seatbelt/
 [__link76]: https://docs.rs/layered/latest/layered/trait.Service.html
 [__link77]: https://docs.rs/fetch/0.23.2/fetch/?search=pipeline::StandardRequestPipeline
 [__link78]: https://docs.rs/rustls
 [__link79]: https://docs.rs/aws-lc-rs
 [__link8]: https://docs.rs/fetch/0.23.2/fetch/?search=HttpClient::get
 [__link80]: https://docs.rs/rustls-platform-verifier
 [__link81]: https://docs.rs/fetch/0.23.2/fetch/?search=options::DecompressionOptions
 [__link82]: https://docs.rs/fetch/0.23.2/fetch/?search=options::DecompressionFormat::ALL
 [__link83]: https://docs.rs/fetch/0.23.2/fetch/?search=options::DecompressionOptions
 [__link84]: https://docs.rs/fetch/0.23.2/fetch/?search=options::DecompressionOptions::max_output_len
 [__link85]: https://docs.rs/fetch/0.23.2/fetch/?search=HttpClientBuilder::response_body_options
 [__link86]: https://docs.rs/http_compression
 [__link87]: https://docs.rs/fetch/0.23.2/fetch/?search=options::DecompressionOptions::formats
 [__link88]: https://docs.rs/fetch/0.23.2/fetch/?search=HttpClientBuilder::decompression
 [__link89]: https://docs.rs/fetch/0.23.2/fetch/?search=options::DecompressionFormat
 [__link9]: https://docs.rs/fetch/0.23.2/fetch/?search=HttpClient::post
 [__link90]: https://docs.rs/fetch/0.23.2/fetch/?search=options::DecompressionFormat
 [__link91]: https://docs.rs/fetch/0.23.2/fetch/?search=options::DecompressionFormat
 [__link92]: https://docs.rs/fetch/0.23.2/fetch/?search=options::DecompressionFormat
 [__link93]: https://docs.rs/fetch/0.23.2/fetch/?search=options::DecompressionFormat::ALL
