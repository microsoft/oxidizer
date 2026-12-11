<div align="center">
 <img src="https://media.githubusercontent.com/media/microsoft/oxidizer/refs/heads/main/crates/templated_uri/logo.png" alt="Templated Uri Logo" width="96">

# Templated Uri

[![crate.io](https://img.shields.io/crates/v/templated_uri.svg)](https://crates.io/crates/templated_uri)
[![docs.rs](https://docs.rs/templated_uri/badge.svg)](https://docs.rs/templated_uri)
[![MSRV](https://img.shields.io/crates/msrv/templated_uri)](https://crates.io/crates/templated_uri)
[![CI](https://github.com/microsoft/oxidizer/actions/workflows/anvil-pr.yml/badge.svg)](https://github.com/microsoft/oxidizer/actions/workflows/anvil-pr.yml)
[![Coverage](https://codecov.io/gh/microsoft/oxidizer/graph/badge.svg?token=FCUG0EL5TI)](https://codecov.io/gh/microsoft/oxidizer)
[![License](https://img.shields.io/badge/license-MIT-blue.svg)](https://github.com/microsoft/oxidizer/blob/main/LICENSE)
<a href="https://github.com/microsoft/oxidizer"><img src="https://raw.githubusercontent.com/microsoft/oxidizer/refs/heads/main/logo.svg" alt="This crate was developed as part of the Oxidizer project" width="20"></a>

</div>

Standards-compliant URI handling with templating, validation, and data classification.

This crate provides comprehensive URI manipulation capabilities designed for HTTP clients
and servers that need type-safe, efficient, and data classification-aware URI handling. It builds
on top of the standard `http` crate while adding additional validation guarantees, templating
capabilities, and data classification features.

## Core Types

The crate centers around several key abstractions:

* [`Uri`][__link0] - Flexible URI type composed of an optional [`BaseUri`][__link1] and an optional path/query
* [`BaseUri`][__link2] - Lightweight type representing an [`Origin`][__link3] and optional base path ([`BasePath`][__link4])
* [`Origin`][__link5] - Validated scheme and authority (non-empty host, optional `u16` port, and no userinfo)
* [`PathAndQueryTemplate`][__link6] - RFC 6570 Level 3 compliant URI templating
* [`Escaped`][__link7] and [`EscapedString`][__link8] - Generic newtype wrapper proving a value is properly escaped for URI components
  by not containing any reserved characters

## Basic Usage

### Simple URI Construction

```rust
use templated_uri::{BaseUri, PathAndQuery, Uri};

// Create the base (scheme + authority, optionally a path prefix)
let base_uri = BaseUri::from_static("https://api.example.com");

// Create a path (can be static for zero-allocation)
let path: PathAndQuery = PathAndQuery::from_static("/api/v1/users");

// Combine into complete URI
let uri = Uri::default().with_base(base_uri).with_path_and_query(path);
assert_eq!(
    uri.to_string().declassify_ref(),
    "https://api.example.com/api/v1/users"
);
```

### Templated URIs

For dynamic URIs with variable components, use the templating system:

```rust
use templated_uri::{BaseUri, EscapedString, PathAndQueryTemplate, Uri, templated};

#[templated(template = "/users/{user_id}/posts/{post_id}", unredacted)]
#[derive(Clone)]
struct UserPostPath {
    user_id: u32,
    post_id: EscapedString,
}

let path = UserPostPath {
    user_id: 42,
    post_id: EscapedString::escape("my-post"),
};

let uri = Uri::default()
    .with_base(BaseUri::from_static("https://api.example.com"))
    .with_path_and_query(path);
```

## URI Escaping Guarantees

The [`Escaped<T>`][__link9] newtype wraps values that are guaranteed
to contain only valid URI characters. This prevents common URI injection vulnerabilities:

```rust
use templated_uri::EscapedString;

// This will succeed - percent-encodes any invalid characters
let encoded = EscapedString::escape("hello world?foo=bar");
assert_eq!(encoded.as_str(), "hello%20world%3Ffoo%3Dbar");

// This will succeed - contains only valid characters
let valid = EscapedString::try_new("hello-world_123").unwrap();
assert_eq!(valid.as_str(), "hello-world_123");

// try_new() fails on URI-reserved characters
let invalid = EscapedString::try_new("hello world?foo=bar");
assert!(invalid.is_err());
```

Built-in valid types include numeric types (`u32`, `u64`, etc.), `Uuid` (with the `uuid` feature),
IP addresses, and validated [`EscapedString`][__link10] instances.

## Telemetry Labels

For complex templates, use the `label` attribute to provide a concise identifier
for telemetry. When present, the label takes precedence over the template string.

```rust
use templated_uri::{EscapedString, templated};

#[templated(
    template = "/{org}/users/{user_id}/reports/{report_type}",
    label = "user_report",
    unredacted
)]
struct ReportPath {
    org: EscapedString,
    user_id: EscapedString,
    report_type: EscapedString,
}
```

## Data Classification

The crate integrates with `data_privacy` to track data sensitivity levels
in URIs. This is particularly important for compliance and data security:

```rust
use data_privacy::Sensitive;
use templated_uri::{EscapedString, templated};

#[templated(template = "/{org_id}/user/{user_id}/")]
#[derive(Clone)]
struct UserPath {
    #[unredacted]
    org_id: EscapedString,
    user_id: Sensitive<EscapedString>,
}
```

## RFC 6570 Template Compliance

The templating system implements [RFC 6570][__link11]
Level 3 URI Template specification. Supported expansions include:

* Simple string expansion: `{var}`
* Reserved string expansion: `{+var}`
* Path segments: `{/var}`
* Query parameters: `{?var}`
* Query continuation: `{&var}`

Note: Fragment expansion (`{#var}`) from RFC 6570 is **not supported** because URI
fragments are stripped by the `http` crate and ignored by HTTP clients.

Template variables must implement [`Escape`][__link12] (except for reserved expansions,
which use [`Raw`][__link13]) to ensure the resulting URI is valid.

### Undefined Values (`Option<T>`)

Per [RFC 6570 section 2.3][__link14], template
variables may be *undefined*. Use `Option<T>` to model this: a `None` value is treated
as undefined and the variable (along with its prefix or separator) is omitted from the
rendered URI.

```rust
use templated_uri::{EscapedString, PathAndQueryTemplate, templated};

#[templated(template = "/items{?query,limit}", unredacted)]
struct ItemSearch {
    query: EscapedString,
    limit: Option<u32>,
}

// With limit defined:
let path = ItemSearch {
    query: EscapedString::from_static("rust"),
    limit: Some(10),
};
assert_eq!(path.render(), "/items?query=rust&limit=10");

// With limit undefined:
let path = ItemSearch {
    query: EscapedString::from_static("rust"),
    limit: None,
};
assert_eq!(path.render(), "/items?query=rust");
```

## Origin and Authority Validation

[`Origin`][__link15], [`BaseUri`][__link16], and [`Uri`][__link17] do not support userinfo (`@`) in the
authority, such as `https://user:password@example.com/`. Every constructor
rejects userinfo with a [`UriError`][__link18] across all schemes and never echoes
credentials in the error message. [`Origin`][__link19] and [`BaseUri`][__link20] render
unredacted in logs and telemetry, and
[RFC 6454, section 4][__link21],
[RFC 9110, section 4.2.4][__link22],
and [RFC 3986, section 3.2.1][__link23]
exclude, forbid, or deprecate credentials in URIs.

Authorities must contain a non-empty host without stray brackets or URI
delimiters ([RFC 3986, sections 3.2 and 3.2.2][__link24]
and [RFC 9110, section 4.2.1][__link25]).
Explicit ports must contain only ASCII digits in the `u16` range
(`0..=65535`, [RFC 3986, section 3.2.3][__link26]
and [RFC 9293, section 3.1][__link27]).
A trailing colon with an empty port, such as `https://example.com:`, is
accepted and stripped
([RFC 3986, section 6.2.3][__link28]
and [RFC 9110, section 4.2.3][__link29]).
Schemes must conform to
[RFC 3986, section 3.1][__link30],
and [`Uri`][__link31] rejects scheme-less authority-form targets such as
`example.com:443`
([RFC 3986, section 3][__link32]
and [RFC 9112, section 3.2.3][__link33]).

## Integration with HTTP Ecosystem

This crate seamlessly integrates with the broader Rust HTTP ecosystem by re-exporting
and building upon the standard [`http`][__link34] crate types. The resulting [`Uri`][__link35] can be converted
to an [`http::Uri`][__link36] for use with HTTP clients
and servers based on [`hyper`][__link37] like [`reqwest`][__link38].


<hr/>
<sub>
This crate was developed as part of <a href="https://github.com/microsoft/oxidizer">The Oxidizer Project</a>. Browse this crate's <a href="https://github.com/microsoft/oxidizer/tree/main/crates/templated_uri">source code</a>.
</sub>

 [__cargo_doc2readme_dependencies_info]: ggGmYW0CYXZlMC43LjNhdIQb8bF3UKsX8aobYl52SBWntesbTwFgtHUrOdgbtQ14xc3JbPJhYvRhcoQbNdxB6nagHlwbk8WZL_ePQ_wb9I5Hwj1GbIobpVJC3hRnz0ZhZIKCZGh0dHBlMS41LjCCbXRlbXBsYXRlZF91cmllMC44LjA
 [__link0]: https://docs.rs/templated_uri/0.8.0/templated_uri/?search=Uri
 [__link1]: https://docs.rs/templated_uri/0.8.0/templated_uri/?search=BaseUri
 [__link10]: https://docs.rs/templated_uri/0.8.0/templated_uri/?search=EscapedString
 [__link11]: https://datatracker.ietf.org/doc/html/rfc6570
 [__link12]: https://docs.rs/templated_uri/0.8.0/templated_uri/?search=Escape
 [__link13]: https://docs.rs/templated_uri/0.8.0/templated_uri/?search=Raw
 [__link14]: https://datatracker.ietf.org/doc/html/rfc6570#section-2.3
 [__link15]: https://docs.rs/templated_uri/0.8.0/templated_uri/?search=Origin
 [__link16]: https://docs.rs/templated_uri/0.8.0/templated_uri/?search=BaseUri
 [__link17]: https://docs.rs/templated_uri/0.8.0/templated_uri/?search=Uri
 [__link18]: https://docs.rs/templated_uri/0.8.0/templated_uri/?search=UriError
 [__link19]: https://docs.rs/templated_uri/0.8.0/templated_uri/?search=Origin
 [__link2]: https://docs.rs/templated_uri/0.8.0/templated_uri/?search=BaseUri
 [__link20]: https://docs.rs/templated_uri/0.8.0/templated_uri/?search=BaseUri
 [__link21]: https://www.rfc-editor.org/rfc/rfc6454.html#section-4
 [__link22]: https://www.rfc-editor.org/rfc/rfc9110.html#section-4.2.4
 [__link23]: https://www.rfc-editor.org/rfc/rfc3986.html#section-3.2.1
 [__link24]: https://www.rfc-editor.org/rfc/rfc3986.html#section-3.2
 [__link25]: https://www.rfc-editor.org/rfc/rfc9110.html#section-4.2.1
 [__link26]: https://www.rfc-editor.org/rfc/rfc3986.html#section-3.2.3
 [__link27]: https://www.rfc-editor.org/rfc/rfc9293.html#section-3.1
 [__link28]: https://www.rfc-editor.org/rfc/rfc3986.html#section-6.2.3
 [__link29]: https://www.rfc-editor.org/rfc/rfc9110.html#section-4.2.3
 [__link3]: https://docs.rs/templated_uri/0.8.0/templated_uri/?search=Origin
 [__link30]: https://www.rfc-editor.org/rfc/rfc3986.html#section-3.1
 [__link31]: https://docs.rs/templated_uri/0.8.0/templated_uri/?search=Uri
 [__link32]: https://www.rfc-editor.org/rfc/rfc3986.html#section-3
 [__link33]: https://www.rfc-editor.org/rfc/rfc9112.html#section-3.2.3
 [__link34]: https://docs.rs/http/latest/http/
 [__link35]: https://docs.rs/templated_uri/0.8.0/templated_uri/?search=Uri
 [__link36]: https://docs.rs/http/1.5.0/http/?search=Uri
 [__link37]: https://docs.rs/hyper/latest/hyper/
 [__link38]: https://docs.rs/reqwest/latest/reqwest/
 [__link4]: https://docs.rs/templated_uri/0.8.0/templated_uri/?search=BasePath
 [__link5]: https://docs.rs/templated_uri/0.8.0/templated_uri/?search=Origin
 [__link6]: https://docs.rs/templated_uri/0.8.0/templated_uri/?search=PathAndQueryTemplate
 [__link7]: https://docs.rs/templated_uri/0.8.0/templated_uri/?search=Escaped
 [__link8]: https://docs.rs/templated_uri/0.8.0/templated_uri/?search=EscapedString
 [__link9]: https://docs.rs/templated_uri/0.8.0/templated_uri/?search=Escaped
