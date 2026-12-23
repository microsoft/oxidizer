<div align="center">
 <img src="https://media.githubusercontent.com/media/microsoft/oxidizer/refs/heads/main/crates/http_headers/logo.png" alt="Http Headers Logo" width="96">

# Http Headers

[![crate.io](https://img.shields.io/crates/v/http_headers.svg)](https://crates.io/crates/http_headers)
[![docs.rs](https://docs.rs/http_headers/badge.svg)](https://docs.rs/http_headers)
[![MSRV](https://img.shields.io/crates/msrv/http_headers)](https://crates.io/crates/http_headers)
[![CI](https://github.com/microsoft/oxidizer/actions/workflows/anvil-pr.yml/badge.svg)](https://github.com/microsoft/oxidizer/actions/workflows/anvil-pr.yml)
[![Coverage](https://codecov.io/gh/microsoft/oxidizer/graph/badge.svg?token=FCUG0EL5TI)](https://codecov.io/gh/microsoft/oxidizer)
[![License](https://img.shields.io/badge/license-MIT-blue.svg)](https://github.com/microsoft/oxidizer/blob/main/LICENSE)
<a href="https://github.com/microsoft/oxidizer"><img src="https://raw.githubusercontent.com/microsoft/oxidizer/refs/heads/main/logo.svg" alt="This crate was developed as part of the Oxidizer project" width="20"></a>

</div>

Efficient and robust HTTP header parsing and creation.

This crate provides:

* Highly optimized parsing of incoming HTTP headers which produce owned or borrowed
  strongly-typed Rust structs. These parsers insulate your code from badly formed
  headers.

* Highly optimized production of headers, ensuring the headers are well-formed.

Header parsing and production are abstracted over their source and destination.
The optional `http` feature integrates with
[`HeaderMap`][__link0]
plus generic [`Request`][__link1]
and [`Response`][__link2]
values from the [`http`][__link3] crate.

## Parsing headers

Headers are parsed from an implementation of the [`source::FieldSource`][__link4] trait. The `http` crate feature
implements this trait for [`HeaderMap`][__link5],
[`Request`][__link6], and
[`Response`][__link7].
Once you have a source, you can choose to parse into borrowed views or owned structs.
Prefer borrowed views when the decoded value does not need to outlive the
source as they are generally faster. Use owned structs when the parsed header
data needs to be retained (such as in a cache).

Source and sink operations use static field-name descriptors, including
custom names stored in a `static LazyLock<FieldName>`. Locally constructed
runtime names are supported by [`FieldName`][__link8] for validation and conversion,
but dynamic lookup and mutation must use the container’s native API.

[`Field::view`][__link9] returns a header’s
borrowed `*View` type, whose lifetime is tied to the source.

```rust
use http::HeaderMap;
use http_headers::headers::{ContentType, UserAgent};

// create a HeaderMap to show how to read from it
let mut headers = HeaderMap::new();
headers.insert(
    http::header::USER_AGENT,
    http::HeaderValue::from_static("example-client/1.0"),
);
headers.insert(
    http::header::CONTENT_TYPE,
    http::HeaderValue::from_static("application/json; charset=utf-8"),
);

if let Some(agent) = UserAgent::view(&headers)? {
    assert_eq!(agent.to_str()?, "example-client/1.0");
}

if let Some(content_type) = ContentType::view(&headers)? {
    assert_eq!(content_type.type_()?, "application");
    assert_eq!(content_type.subtype()?, "json");
    assert_eq!(
        content_type.parameter("charset")?,
        Some(b"utf-8".as_slice())
    );
}
```

Prefer `view` unless the decoded value must outlive the source. Use
[`Field::owned`][__link10] when you need to retain, move, or independently
store the result:

```rust
use http::HeaderMap;
use http_headers::headers::UserAgent;

let mut headers = HeaderMap::new();
headers.insert(
    http::header::USER_AGENT,
    http::HeaderValue::from_static("example-client/1.0"),
);

let owned = UserAgent::owned(&headers)?.expect("User-Agent is present");
drop(headers);
assert_eq!(owned.as_bytes(), b"example-client/1.0");
```

Both methods return `Ok(None)` when the header is absent and `Err` when a
present value is malformed.

### Reading validated members

Structured headers expose semantic values as well as their original wire
representation. `AllowOwned::methods()` yields case-sensitive method tokens;
`VaryOwned::entries()` distinguishes wildcard members from case-insensitive
field names. These borrowed member reads do not allocate.

```rust
use http_headers::headers::{AllowOwned, MethodView, VaryOwned};

let allow = AllowOwned::try_from("GET, HEAD, CUSTOM")?;
assert!(allow.methods().any(|method| method == MethodView::GET));
assert!(!allow.methods().any(|method| method == MethodView::POST));

let vary = VaryOwned::try_from("Accept-Encoding, X-Tenant")?;
assert!(!vary.contains_wildcard());
assert!(vary.entries().any(|entry| {
    entry
        .field_name()
        .is_some_and(|name| name.eq_ignore_ascii_case("x-tenant"))
}));
```

The Accept family exposes typed ranges, parameters, and exact quality
weights through `entries()`. Location exposes URI-reference components
through `uri_reference()`. Host and Allow-Origin retain parsed authority
components. Semantic access does not sort lists or replace the original
field lines used for forwarding.

## Producing headers

You produce headers by populating an implementation of the [`sink::FieldSink`][__link11] trait. The
`http` cargo feature implements this trait for
[`HeaderMap`][__link12],
[`Request`][__link13], and
[`Response`][__link14].

Enabling a header-family feature exposes `sink::FieldSinkExt`, whose fluent
methods work for any sink. Core-only builds use [`sink::FieldSink`][__link15] directly.

```rust
use std::time::Duration;

use http::HeaderMap;
use http_headers::headers::{CacheControl, ContentType};
use http_headers::sink::FieldSinkExt;

let mut headers = HeaderMap::new();
headers
    .set_content_type(ContentType::json())?
    .set_content_length(1_024)?
    .set_cache_control(CacheControl::public().max_age(Duration::from_secs(60)))?;
```

An owned value can insert itself when it has already been constructed:

```rust
use http::HeaderMap;
use http_headers::headers::LocationOwned;

let mut headers = HeaderMap::new();
LocationOwned::try_from("/next")?.insert_into(&mut headers)?;
```

A borrowed view can also be forwarded directly to another sink:

```rust
use http::HeaderMap;
use http_headers::headers::UserAgent;

let mut incoming = HeaderMap::new();
incoming.insert(
    http::header::USER_AGENT,
    http::HeaderValue::from_static("example-client/1.0"),
);

let mut outgoing = HeaderMap::new();
if let Some(agent) = UserAgent::view(&incoming)? {
    agent.insert_into(&mut outgoing)?;
}
```

[`Field::insert`][__link16] is the generic alternative when the descriptor type is
already known. It replaces all existing field lines for that header;
[`Field::remove`][__link17] removes them instead.

```rust
use http::HeaderMap;
use http_headers::headers::{UserAgent, UserAgentOwned};

let mut headers = HeaderMap::new();
UserAgent::insert(
    &mut headers,
    UserAgentOwned::try_from_static("example-client/1.0")?,
)?;
UserAgent::remove(&mut headers);
```

Repeated field lines remain separate. In particular, `Set-Cookie` values are
never comma-joined:

```rust
use http::HeaderMap;
use http_headers::headers::{SetCookie, SetCookieOwned};

let mut cookies = SetCookieOwned::new();
cookies.push_str("session=abc; Path=/; HttpOnly")?;
cookies.push_str("theme=dark; Path=/")?;

let mut headers = HeaderMap::new();
SetCookie::insert(&mut headers, cookies)?;
assert_eq!(headers.get_all(http::header::SET_COOKIE).iter().count(), 2);
```

## Serialization

The `serde` cargo feature implements Serde serialization and deserialization for every owned header
struct, [`FieldName`][__link18], [`FieldValue`][__link19], and [`sink::EncodedValues`][__link20].
Typed headers serialize as the ordered sequence of field values produced by
their encoder and deserialize through relaxed validation, which includes
strict syntax and the documented interoperability deviations. Typed header
deserialization enforces the custom-source decode budgets (64 KiB total
bytes, 128 lines, and 1,024 list items). Owned values whose emitted
field-value sequence satisfies both the applicable per-header field-line
syntax and those decode budgets round-trip losslessly to their canonical
owned representation, while larger values constructed directly or decoded
from `http::HeaderMap` serialize cleanly and fail deserialization with a
Serde deserializer error reporting that the source limit was exceeded
(rather than returning [`DecodeError`][__link21] / [`DecodeErrorKind::SourceLimitExceeded`][__link22]
directly).

Preservation of original wire bytes, repeated line boundaries, and
sensitivity markers is type-specific: types such as `SetCookieOwned` retain
repeated line boundaries, whereas normalizing types such as
`SecWebSocketVersionOwned` emit a single canonical line and discard the
original ordering, repetition, surrounding whitespace, and sensitivity.
Callers that need exact physical lines and sensitivity markers should
serialize raw [`FieldValue`][__link23] or [`sink::EncodedValues`][__link24], which are also
exempt from the typed-header decode budgets:

```rust
use http_headers::headers::UserAgentOwned;

let header = UserAgentOwned::try_from("example-client/1.0")?;
let json = serde_json::to_string(&header)?;
let decoded: UserAgentOwned = serde_json::from_str(&json)?;
assert_eq!(decoded.as_bytes(), header.as_bytes());
```

For headers that store individual lines, such as `SetCookieOwned`, repeated lines retain their boundaries:

```rust
use http_headers::headers::SetCookieOwned;

let mut cookies = SetCookieOwned::new();
cookies.push_str("session=abc")?;
cookies.push_str("theme=dark")?;
let json = serde_json::to_string(&cookies)?;
let decoded: SetCookieOwned = serde_json::from_str(&json)?;
assert_eq!(decoded.len(), 2);
```

Serialization is not redaction. Sensitive values include their original
bytes and an explicit sensitivity marker, so serialized data must be
protected like the header value itself:

```rust
use http_headers::{FieldSensitivity, FieldValue};

let secret =
    FieldValue::from_static("credential").with_sensitivity(FieldSensitivity::Sensitive);
let json = serde_json::to_string(&secret)?;
let decoded: FieldValue = serde_json::from_str(&json)?;
assert_eq!(decoded.as_bytes(), b"credential");
assert!(decoded.is_sensitive());
```

## Strict and relaxed reads

[`Field::view`][__link25] and [`Field::owned`][__link26] use strict syntax. Applications that
must accept specific common deviations can request [`DecodeMode::Relaxed`][__link27]
through [`Field::view_with`][__link28] or [`Field::owned_with`][__link29]:

```rust
use http_headers::DecodeMode;
use http_headers::headers::AcceptEncoding;

let mut headers = http::HeaderMap::new();
headers.insert(
    http::header::ACCEPT_ENCODING,
    http::HeaderValue::from_static("gzip; q = .5"),
);

assert!(AcceptEncoding::view(&headers).is_err());
assert!(AcceptEncoding::view_with(&headers, DecodeMode::Relaxed)?.is_some());
```

Relaxed mode is not a general validation bypass. Each header documents the
additional forms it accepts, and the original field bytes are preserved.

## Sensitive values

Authorization, `Location`, and cookie values are marked sensitive so their
`Debug` representations and compatible sinks do not reveal their contents.
Basic authentication can be read through a borrowed view while reusing
caller-owned decode storage:

```rust
use http::HeaderMap;
use http_headers::headers::{Authorization, Basic, BasicCredentials};

let mut headers = HeaderMap::new();
headers.insert(
    http::header::AUTHORIZATION,
    http::HeaderValue::from_static("Basic QWxhZGRpbjpvcGVuIHNlc2FtZQ=="),
);

let authorization = Authorization::<Basic>::view(&headers)?.expect("Authorization is present");
let mut credentials = BasicCredentials::new();
let decoded = authorization.extract(&mut credentials)?;
assert_eq!(decoded.username(), b"Aladdin");
credentials.clear();
```

`BasicCredentials` zeroizes decoded bytes when cleared, reused, or dropped.

## Defining a custom single-value header

Implement [`SingleValueField`][__link30] when a custom header is represented by exactly
one field line. The crate then supplies its [`Field`][__link31] implementation,
including borrowed and owned reads, singleton cardinality checks, insertion,
and removal.

```rust
use std::sync::LazyLock;

use http_headers::{
    DecodeError, DecodeErrorKind, FieldName, FieldValue, FieldValueRef, SingleValueField,
};

static REQUEST_ID: LazyLock<FieldName> =
    LazyLock::new(|| FieldName::from_static("x-request-id"));

struct RequestId;

#[derive(Clone, Debug, Eq, PartialEq)]
struct RequestIdOwned(FieldValue);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct RequestIdView<'a>(FieldValueRef<'a>);

fn is_token(bytes: &[u8]) -> bool {
    !bytes.is_empty()
        && bytes
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(byte))
}

impl SingleValueField for RequestId {
    type View<'a> = RequestIdView<'a>;
    type Owned = RequestIdOwned;

    fn name() -> &'static FieldName {
        &REQUEST_ID
    }

    fn decode_view(value: FieldValueRef<'_>) -> Result<Self::View<'_>, DecodeError> {
        if is_token(value.as_bytes()) {
            Ok(RequestIdView(value))
        } else {
            Err(DecodeError::new(&REQUEST_ID, DecodeErrorKind::InvalidToken))
        }
    }

    fn decode_owned(value: FieldValue) -> Result<Self::Owned, DecodeError> {
        if is_token(value.as_bytes()) {
            Ok(RequestIdOwned(value))
        } else {
            Err(DecodeError::new(&REQUEST_ID, DecodeErrorKind::InvalidToken))
        }
    }

    fn as_field_value(value: &Self::Owned) -> &FieldValue {
        &value.0
    }

    fn into_field_value(value: Self::Owned) -> FieldValue {
        value.0
    }
}
```

## Performance

[`docs/PERF.md`][__link32]
records comparative typed-decode-and-read measurements against `headers 0.4.1`.
Results vary by header, ownership mode, and hardware, and include both faster
and slower cases. The table does not measure comparative header production or
end-to-end request processing. Borrowed reads generally avoid allocations.

## Cargo features

* `headers-all` (enabled by default): all built-in typed header families.
* `headers-authorization`, `headers-cache-control`, `headers-conditional`,
  `headers-content-length`, `headers-content-type`, `headers-cors`,
  `headers-etag`, `headers-location`, `headers-negotiation`, `headers-range`,
  `headers-security`, `headers-set-cookie`, `headers-user-agent`, and
  `headers-websocket`: individual built-in header families.
* `http`: optional adapter for `http::HeaderMap` and the `http` crate’s name,
  value, and method types.
* `serde`: serialization and deserialization for owned headers,
  [`FieldName`][__link33], [`FieldValue`][__link34], and [`sink::EncodedValues`][__link35].

Disable default features to use only the core source, sink, name, and value
APIs, then enable only the header families an application needs.

### Public dependency policy

[`FieldValue`][__link36] intentionally exposes unconditional conversions with
[`bytes::Bytes`][__link37]
(`FieldValue::from_shared`, `FieldValue::into_shared`, `TryFrom<Bytes>`, and
`From<FieldValue> for Bytes`) as a stable 1.x ecosystem interoperability type
for zero-copy shared header buffers. Integration with the `http` and `serde`
crates remains opt-in behind their respective Cargo features.

## What about trailers?

Although this crate is named `http_headers`, it fully supports trailers as well.
The crate doesn’t currently expose any trailer-specific structs however, so you
would need to define those structs and implement the parsers yourself as implementations
of the traits in this crate.

## Alternate crates

This crate is an alternative to the popular [`headers`][__link38] crate.
`http_headers` has the following benefits:

* Faster decoding for some headers in the measured configurations
* Supports more headers
* Performs more robust validation to avoid downstream surprises
* Supports explicit relaxed parsing options to support common malformed headers
* Supports serde


<hr/>
<sub>
This crate was developed as part of <a href="https://github.com/microsoft/oxidizer">The Oxidizer Project</a>. Browse this crate's <a href="https://github.com/microsoft/oxidizer/tree/main/crates/http_headers">source code</a>.
</sub>

 [__cargo_doc2readme_dependencies_info]: ggGmYW0CYXZlMC43LjNhdIQbPTp3K12xoq0biX-aGTYyb3AbSoAMzPxstf0bSr3SkQYGI9thYvRhcoQbDwwg9uG9K_obuOiHLZA05rcbdGKai6bueEgbmppyd8KCItxhZIGCbGh0dHBfaGVhZGVyc2UwLjEuNQ
 [__link0]: https://docs.rs/http/latest/http/header/struct.HeaderMap.html
 [__link1]: https://docs.rs/http/latest/http/request/struct.Request.html
 [__link10]: https://docs.rs/http_headers/0.1.5/http_headers/?search=Field::owned
 [__link11]: https://docs.rs/http_headers/0.1.5/http_headers/?search=sink::FieldSink
 [__link12]: https://docs.rs/http/latest/http/header/struct.HeaderMap.html
 [__link13]: https://docs.rs/http/latest/http/request/struct.Request.html
 [__link14]: https://docs.rs/http/latest/http/response/struct.Response.html
 [__link15]: https://docs.rs/http_headers/0.1.5/http_headers/?search=sink::FieldSink
 [__link16]: https://docs.rs/http_headers/0.1.5/http_headers/?search=Field::insert
 [__link17]: https://docs.rs/http_headers/0.1.5/http_headers/?search=Field::remove
 [__link18]: https://docs.rs/http_headers/0.1.5/http_headers/?search=FieldName
 [__link19]: https://docs.rs/http_headers/0.1.5/http_headers/?search=FieldValue
 [__link2]: https://docs.rs/http/latest/http/response/struct.Response.html
 [__link20]: https://docs.rs/http_headers/0.1.5/http_headers/?search=sink::EncodedValues
 [__link21]: https://docs.rs/http_headers/0.1.5/http_headers/?search=DecodeError
 [__link22]: https://docs.rs/http_headers/0.1.5/http_headers/?search=DecodeErrorKind::SourceLimitExceeded
 [__link23]: https://docs.rs/http_headers/0.1.5/http_headers/?search=FieldValue
 [__link24]: https://docs.rs/http_headers/0.1.5/http_headers/?search=sink::EncodedValues
 [__link25]: https://docs.rs/http_headers/0.1.5/http_headers/?search=Field::view
 [__link26]: https://docs.rs/http_headers/0.1.5/http_headers/?search=Field::owned
 [__link27]: https://docs.rs/http_headers/0.1.5/http_headers/?search=DecodeMode::Relaxed
 [__link28]: https://docs.rs/http_headers/0.1.5/http_headers/?search=Field::view_with
 [__link29]: https://docs.rs/http_headers/0.1.5/http_headers/?search=Field::owned_with
 [__link3]: https://crates.io/crates/http
 [__link30]: https://docs.rs/http_headers/0.1.5/http_headers/?search=SingleValueField
 [__link31]: https://docs.rs/http_headers/0.1.5/http_headers/?search=Field
 [__link32]: https://github.com/microsoft/oxidizer/blob/main/crates/http_headers/docs/PERF.md
 [__link33]: https://docs.rs/http_headers/0.1.5/http_headers/?search=FieldName
 [__link34]: https://docs.rs/http_headers/0.1.5/http_headers/?search=FieldValue
 [__link35]: https://docs.rs/http_headers/0.1.5/http_headers/?search=sink::EncodedValues
 [__link36]: https://docs.rs/http_headers/0.1.5/http_headers/?search=FieldValue
 [__link37]: https://docs.rs/bytes/latest/bytes/struct.Bytes.html
 [__link38]: https://crates.io/crates/headers
 [__link4]: https://docs.rs/http_headers/0.1.5/http_headers/?search=source::FieldSource
 [__link5]: https://docs.rs/http/latest/http/header/struct.HeaderMap.html
 [__link6]: https://docs.rs/http/latest/http/request/struct.Request.html
 [__link7]: https://docs.rs/http/latest/http/response/struct.Response.html
 [__link8]: https://docs.rs/http_headers/0.1.5/http_headers/?search=FieldName
 [__link9]: https://docs.rs/http_headers/0.1.5/http_headers/?search=Field::view
