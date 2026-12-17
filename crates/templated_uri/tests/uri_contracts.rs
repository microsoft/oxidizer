// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! URI joining, redaction, and validation contracts.

use std::fmt::{self, Formatter};

use data_privacy::simple_redactor::{SimpleRedactor, SimpleRedactorMode};
use data_privacy::{DataClass, RedactedDebug, RedactedDisplay, RedactedToString, Redactor, Sensitive};
use ohno::Labeled;
use templated_uri::{BasePath, BaseUri, EscapedString, Origin, PathAndQuery, PathAndQueryTemplate, Uri, UriError, templated};

const SECRET: DataClass = DataClass::new("test", "secret");

#[test]
fn owned_base_path_rejects_malformed_http_input() {
    for value in ["/bad\npath/".to_owned(), "relative/".to_owned()] {
        let error = BasePath::try_from(value).unwrap_err();
        assert!(!error.to_string().is_empty());
    }
}

#[templated(template = "/{+raw}", unredacted)]
struct InvalidPath {
    raw: String,
}

#[test]
fn component_conversion_and_invalid_template_errors_propagate() {
    BaseUri::try_from_raw_parts("invalid scheme", "example.com", 443, "/").unwrap_err();
    BaseUri::try_from_raw_parts("https", "example.com", 443, "/missing_end").unwrap_err();
    for base in [None, Some(BaseUri::from_static("https://example.com/api/"))] {
        let uri = Uri::from(InvalidPath { raw: "\n".to_owned() });
        let uri = match base {
            Some(base) => uri.with_base(base),
            None => uri,
        };
        http::Uri::try_from(uri).unwrap_err();
    }
}

struct PassThrough;

impl Redactor for PassThrough {
    fn redacts(&self, _: &DataClass) -> bool {
        false
    }

    fn redact(&self, _: &DataClass, value: &str, output: &mut dyn std::fmt::Write) -> std::fmt::Result {
        output.write_str(value)
    }
}

#[test]
fn redacted_relative_and_based_paths() {
    let redactor = PassThrough;
    let relative = Uri::from(PathAndQuery::from_static("/users"));
    assert_eq!(relative.to_redacted_string(&redactor), "/users");
    let based = relative.with_base(BaseUri::from_static("https://example.com/api/"));
    assert_eq!(based.to_redacted_string(&redactor), "https://example.com/api/users");
    assert_eq!(based.to_string().declassify_ref(), "https://example.com/api/users");
}

#[templated(template = "/{tenant}/books/{book}")]
struct TenantBookPath {
    tenant: Sensitive<EscapedString>,
    #[unredacted]
    book: EscapedString,
}

#[templated(template = "/books/{book}/reviews/{review}", unredacted)]
struct ReviewPath {
    book: EscapedString,
    review: EscapedString,
}

#[test]
fn redacted_uri_drops_only_the_slashes_that_the_request_drops() {
    // The request joins the path to the base path without the slashes before the first character of the path that is
    // not a slash. So the redacted URI keeps the slash after an erased tenant, and drops the slash after an empty tenant.
    let tenant_book = |tenant| {
        Uri::from(TenantBookPath {
            tenant: Sensitive::new(EscapedString::from_static(tenant), SECRET),
            book: EscapedString::from_static("1"),
        })
        .with_base(BaseUri::from_static("https://example.com"))
    };
    let review = Uri::from(ReviewPath {
        book: EscapedString::from_static("1"),
        review: EscapedString::from_static("42"),
    })
    .with_base(BaseUri::from_static("https://example.com/api/"));
    let erase = SimpleRedactor::with_mode(SimpleRedactorMode::Erase);

    assert_eq!(
        [
            tenant_book("acme").to_redacted_string(&PassThrough),
            tenant_book("acme").to_redacted_string(&erase),
            tenant_book("").to_redacted_string(&erase),
            review.to_redacted_string(&PassThrough),
        ],
        [
            "https://example.com/acme/books/1",
            "https://example.com//books/1",
            "https://example.com/books/1",
            "https://example.com/api/books/1/reviews/42",
        ]
    );
}

#[derive(Debug)]
struct ManualBookPath;

impl RedactedDisplay for ManualBookPath {
    fn fmt(&self, redactor: &dyn Redactor, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(if redactor.redacts(&SECRET) { "/books/{book}" } else { "/books/1" })
    }
}

impl PathAndQueryTemplate for ManualBookPath {
    fn render(&self) -> String {
        String::from("/books/1")
    }

    fn to_path_and_query(&self) -> Result<http::uri::PathAndQuery, UriError> {
        Ok(http::uri::PathAndQuery::from_static("/books/1"))
    }

    fn template(&self) -> &'static str {
        "/books/{book}"
    }

    fn format_template(&self) -> &'static str {
        "/books/{book}"
    }

    fn label(&self) -> Option<&'static str> {
        None
    }
}

#[test]
fn path_of_redacted_uri_asks_the_redactor_whether_it_redacts() {
    let uri = Uri::from(PathAndQuery::from_template(ManualBookPath)).with_base(BaseUri::from_static("https://example.com"));

    assert_eq!(
        [
            uri.to_redacted_string(&PassThrough),
            uri.to_redacted_string(&SimpleRedactor::with_mode(SimpleRedactorMode::Erase)),
        ],
        ["https://example.com/books/1", "https://example.com/books/{book}"]
    );
}

#[test]
fn rendered_presence_contract_and_joining() {
    let rendered = http::uri::PathAndQuery::from_static("/users?x=1");
    let uri = Uri::from(PathAndQuery::from_static("/users?x=1"));
    let error = uri.to_http_uri(None).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("rendered path must be provided if and only if the URI has a path")
    );
    for base in ["https://example.com", "https://example.com/", "https://example.com/api/"] {
        let based = uri.clone().with_base(BaseUri::from_static(base));
        assert_eq!(based.to_http_uri(&rendered).unwrap(), http::Uri::try_from(based).unwrap());
    }
    for path in ["/", "//", "///", "/users", "//users"] {
        let uri = Uri::from(PathAndQuery::try_from(path).unwrap()).with_base(BaseUri::from_static("https://example.com/api/"));
        let rendered = http::uri::PathAndQuery::try_from(path).unwrap();
        let expected = format!("https://example.com/api/{}", path.trim_start_matches('/'));
        assert_eq!(uri.to_http_uri(&rendered).unwrap().to_string(), expected);
        assert_eq!(http::Uri::try_from(uri).unwrap().to_string(), expected);
    }
}

#[test]
fn join_rejects_an_oversized_combined_path() {
    let base_path = format!("/{}/", "a".repeat(40_000));
    let other_path = format!("/{}", "b".repeat(40_000));
    let base = format!("https://example.com{base_path}").parse::<BaseUri>().unwrap();
    let other = other_path.parse::<http::uri::PathAndQuery>().unwrap();
    assert!(base_path.len() + other.as_str().trim_start_matches('/').len() > usize::from(u16::MAX));
    base.build_http_uri(other).unwrap_err();
}

#[test]
fn root_join_prefixes_an_asterisk_path() {
    let base = BaseUri::from_static("https://example.com/");
    let path = "*".parse::<http::uri::PathAndQuery>().unwrap();
    assert_eq!(base.build_http_uri(path).unwrap().to_string(), "https://example.com/*");
}

#[test]
fn invalid_base_and_origin_inputs() {
    "not a uri".parse::<Origin>().unwrap_err();
    for input in ["relative/", "/no_end", "/query/?x=1", "bad value"] {
        assert!(input.parse::<BasePath>().is_err(), "{input}");
    }
    assert!("/relative".parse::<Origin>().unwrap_err().to_string().contains("missing scheme"));
    for input in ["not a uri", "https://[", "https://example.com/no_end"] {
        assert!(input.parse::<BaseUri>().is_err(), "{input}");
    }
    "not a uri".parse::<Uri>().unwrap_err();
}

#[test]
fn authority_rejects_userinfo_without_echoing_credentials() {
    let inputs = [
        "https://alice:secret_token@sts.example.test/",
        "https://alice@sts.example.test/",
        "https://@sts.example.test/",
        "https://alice:secret_token@[::1]:8443/",
        "ftp://alice:secret_token@sts.example.test:21/",
    ];

    for input in inputs {
        let origin_err = input.parse::<Origin>().unwrap_err();
        assert_eq!(origin_err.label(), "uri_invalid", "{input}");
        assert!(!origin_err.to_string().contains("secret_token"), "{origin_err}");
        assert!(!origin_err.to_string().contains("alice"), "{origin_err}");

        let base_err = input.parse::<BaseUri>().unwrap_err();
        assert_eq!(base_err.label(), "uri_invalid", "{input}");
        assert!(!base_err.to_string().contains("secret_token"), "{base_err}");
        assert!(!base_err.to_string().contains("alice"), "{base_err}");

        let http_uri: http::Uri = input.parse().unwrap();
        let from_http_err = BaseUri::try_from(&http_uri).unwrap_err();
        assert_eq!(from_http_err.label(), "uri_invalid", "{input}");
        assert!(!from_http_err.to_string().contains("secret_token"), "{from_http_err}");

        let uri_err = input.parse::<Uri>().unwrap_err();
        assert_eq!(uri_err.label(), "uri_invalid", "{input}");
        assert!(!uri_err.to_string().contains("secret_token"), "{uri_err}");

        let json = serde_json::to_string(input).unwrap();
        assert!(
            !serde_json::from_str::<Origin>(&json)
                .unwrap_err()
                .to_string()
                .contains("secret_token")
        );
        assert!(
            !serde_json::from_str::<BaseUri>(&json)
                .unwrap_err()
                .to_string()
                .contains("secret_token")
        );
        assert!(!serde_json::from_str::<Uri>(&json).unwrap_err().to_string().contains("secret_token"));
    }

    let raw_err = BaseUri::try_from_raw_parts("https", "alice:secret_token@sts.example.test", 443, "/").unwrap_err();
    assert_eq!(raw_err.label(), "uri_invalid");
    assert!(!raw_err.to_string().contains("secret_token"));
    assert!(!raw_err.to_string().contains("alice"));
}

#[expect(clippy::unwrap_used, reason = "test helper")]
fn assert_authority_rejected(inputs: &[&str]) {
    for input in inputs {
        let origin_err = input.parse::<Origin>().unwrap_err();
        assert_eq!(origin_err.label(), "uri_invalid", "Origin accepted {input}");

        let base_err = input.parse::<BaseUri>().unwrap_err();
        assert_eq!(base_err.label(), "uri_invalid", "BaseUri accepted {input}");

        let http_uri: http::Uri = input.parse().unwrap();
        let from_http_err = BaseUri::try_from(&http_uri).unwrap_err();
        assert_eq!(from_http_err.label(), "uri_invalid", "BaseUri::try_from accepted {input}");

        let uri_err = input.parse::<Uri>().unwrap_err();
        assert_eq!(uri_err.label(), "uri_invalid", "Uri accepted {input}");
    }
}

#[test]
fn authority_rejects_port_overflow() {
    assert_authority_rejected(&[
        "https://sts.example.test:65536/",
        "http://sts.example.test:65536/",
        "https://sts.example.test:99999999999999999999/",
        "https://[::1]:65536/",
    ]);
}

#[test]
fn authority_rejects_non_digit_ports() {
    assert_authority_rejected(&[
        "https://sts.example.test:abc/",
        "https://sts.example.test:80a/",
        "https://sts.example.test:-1/",
        "https://sts.example.test:+443/",
    ]);
}

#[test]
fn authority_rejects_malformed_hosts() {
    assert_authority_rejected(&[
        "https://:8080/",
        "https://:/",
        "https://[]/",
        "https://[]:8080/",
        "https://foo[bar]/",
        "https://foo[::1]/",
        "https://[::1]junk/",
    ]);

    for bad_host in ["", "[]", "foo[bar]", "[::1]junk"] {
        let err = BaseUri::try_from_raw_parts("https", bad_host, 443, "/").unwrap_err();
        assert_eq!(err.label(), "uri_invalid", "try_from_raw_parts accepted host {bad_host}");
    }
}

#[test]
fn empty_port_is_removed() {
    let base: BaseUri = "https://sts.example.test:/".parse().unwrap();
    assert_eq!(base, BaseUri::from_static("https://sts.example.test/"));
    assert_eq!(base.authority().as_str(), "sts.example.test");
    assert_eq!(base.port(), None);
    assert_eq!(base.effective_port(), Some(443));
    assert_eq!(base.try_effective_port().unwrap(), 443);
    assert_eq!(base.to_string(), "https://sts.example.test/");

    let http_base: BaseUri = "http://sts.example.test:/".parse().unwrap();
    assert_eq!(http_base.authority().as_str(), "sts.example.test");
    assert_eq!(http_base.try_effective_port().unwrap(), 80);

    let ipv6_origin: Origin = "https://[::1]:".parse().unwrap();
    assert_eq!(ipv6_origin, Origin::from_static("https://[::1]"));
    assert_eq!(ipv6_origin.authority().as_str(), "[::1]");
    assert_eq!(ipv6_origin.port(), None);
    assert_eq!(ipv6_origin.try_effective_port().unwrap(), 443);

    let ipv6_zone: Origin = "https://[fe80::1%25eth0]:".parse().unwrap();
    assert_eq!(ipv6_zone.authority().as_str(), "[fe80::1%25eth0]");
    assert_eq!(ipv6_zone.port(), None);

    let uri: Uri = "https://sts.example.test:/v1/items".parse().unwrap();
    assert_eq!(uri.to_string().declassify_ref(), "https://sts.example.test/v1/items");
}

#[test]
fn valid_ports_are_preserved() {
    let port_zero: BaseUri = "https://sts.example.test:0/".parse().unwrap();
    assert_eq!(port_zero.port(), Some(0));
    assert_eq!(port_zero.try_effective_port().unwrap(), 0);

    let port_max: BaseUri = "https://sts.example.test:65535/".parse().unwrap();
    assert_eq!(port_max.port(), Some(65535));
    assert_eq!(port_max.try_effective_port().unwrap(), 65535);

    let ipv6_max: BaseUri = "https://[::1]:65535/".parse().unwrap();
    assert_eq!(ipv6_max.port(), Some(65535));
    assert_eq!(ipv6_max.try_effective_port().unwrap(), 65535);
}

#[test]
fn uri_rejects_scheme_less_authority() {
    for input in [
        "sts.example.test:65536",
        "alice:secret_token@sts.example.test",
        "api.example.com",
        "https:other.example.test",
    ] {
        let http_uri: http::Uri = input.parse().unwrap();
        let err = Uri::try_from(http_uri).unwrap_err();
        assert_eq!(err.label(), "uri_invalid", "Uri::try_from accepted {input}");
        assert!(!err.to_string().contains("secret_token"), "{err}");

        let parse_err = input.parse::<Uri>().unwrap_err();
        assert_eq!(parse_err.label(), "uri_invalid", "Uri::from_str accepted {input}");
        assert!(!parse_err.to_string().contains("secret_token"), "{parse_err}");
    }
}

#[test]
fn invalid_schemes_are_rejected() {
    for input in ["1http://sts.example.test/", "a~b://sts.example.test/"] {
        assert_eq!(
            input.parse::<Origin>().unwrap_err().label(),
            "uri_invalid",
            "Origin accepted {input}"
        );
        assert_eq!(
            input.parse::<BaseUri>().unwrap_err().label(),
            "uri_invalid",
            "BaseUri accepted {input}"
        );
        assert_eq!(input.parse::<Uri>().unwrap_err().label(), "uri_invalid", "Uri accepted {input}");
    }

    assert_eq!(
        BaseUri::try_from_raw_parts("", "sts.example.test", 443, "/").unwrap_err().label(),
        "uri_invalid"
    );
}

#[test]
#[should_panic(expected = "static str is not a valid base URI")]
fn base_uri_from_static_panics_on_userinfo() {
    let _ = BaseUri::from_static("https://user:pass@sts.example.test/");
}

#[test]
#[should_panic(expected = "static str is not a valid base URI")]
fn base_uri_from_static_panics_on_port_overflow() {
    let _ = BaseUri::from_static("https://sts.example.test:65536/");
}

#[test]
#[should_panic(expected = "invalid origin passed to Origin::from_static")]
fn origin_from_static_panics_on_userinfo() {
    let _ = Origin::from_static("https://user:pass@sts.example.test");
}

#[test]
#[should_panic(expected = "invalid origin passed to Origin::from_static")]
fn origin_from_static_panics_on_port_overflow() {
    let _ = Origin::from_static("https://sts.example.test:65536");
}

#[test]
fn escape_scans_after_first_reserved_byte() {
    for (input, expected) in [
        ("a b/c", "a%20b%2Fc"),
        ("{a}é/", "%7Ba%7D%C3%A9%2F"),
        (" / ", "%20%2F%20"),
        ("abc/", "abc%2F"),
    ] {
        assert_eq!(EscapedString::from(input).as_str(), expected);
        assert_eq!(EscapedString::from(input.to_owned()).as_str(), expected);
    }
}

#[cfg(feature = "serde")]
#[test]
fn non_string_serde_inputs_fail() {
    serde_json::from_str::<BasePath>("12").unwrap_err();
    serde_json::from_str::<BaseUri>("12").unwrap_err();
    serde_json::from_str::<Origin>("12").unwrap_err();
    serde_json::from_str::<Uri>("12").unwrap_err();
    serde_json::from_str::<PathAndQuery>("12").unwrap_err();
    serde_json::from_str::<EscapedString>("12").unwrap_err();
}

#[test]
fn deserialize_static_path_and_query() {
    let paq: PathAndQuery = serde_json::from_str(r#""/api/v1/users?active=true""#).unwrap();
    assert_eq!(paq.to_string().declassify_ref(), "/api/v1/users?active=true");
}

#[test]
fn deserialize_rejects_missing_leading_slash() {
    serde_json::from_str::<PathAndQuery>(r#""api/v1/users""#).unwrap_err();
}

#[test]
fn deserialize_error_does_not_leak_input() {
    let err = serde_json::from_str::<PathAndQuery>(r#""SECRETPATH_no_slash""#).unwrap_err();
    assert!(
        !err.to_string().contains("SECRETPATH"),
        "deserialize error must not leak the raw input"
    );
}

#[test]
fn path_and_query_does_not_implement_serialize() {
    static_assertions::assert_not_impl_any!(PathAndQuery: serde::Serialize);
}

#[test]
fn deserialize_braces_are_literal_static_content() {
    let paq: PathAndQuery = serde_json::from_str(r#""/users/{id}""#).unwrap();
    assert_eq!(paq.to_string().declassify_ref(), "/users/{id}");
    assert!(paq.label().is_none(), "deserialized value must be a static path, not a template");
}

#[test]
fn formatting_propagates_sink_failures() {
    struct LimitedSink(usize);

    impl std::fmt::Write for LimitedSink {
        fn write_str(&mut self, s: &str) -> std::fmt::Result {
            self.0 = self.0.checked_sub(s.len()).ok_or(std::fmt::Error)?;
            Ok(())
        }
    }

    let redactor = PassThrough;
    for text in [
        "https://example.com",
        "https://example.com:8080",
        "https://[::1]",
        "https://example.com:443",
        "http://example.com:80",
    ] {
        let base = text.parse::<BaseUri>().unwrap();
        let origin = text.parse::<Origin>().unwrap();
        for remaining in 0..base.to_string().len() {
            assert!(std::fmt::write(&mut LimitedSink(remaining), format_args!("{base}")).is_err());
        }
        for remaining in 0..origin.to_string().len() {
            assert!(std::fmt::write(&mut LimitedSink(remaining), format_args!("{origin}")).is_err());
        }
    }
    for uri in [
        Uri::from(PathAndQuery::from_static("/users")),
        Uri::from(PathAndQuery::from_static("/users")).with_base(BaseUri::from_static("https://example.com")),
    ] {
        let length = uri.to_redacted_string(&redactor).len();
        for remaining in 0..length {
            let display = std::fmt::from_fn(|f| RedactedDisplay::fmt(&uri, &redactor, f));
            let debug = std::fmt::from_fn(|f| RedactedDebug::fmt(&uri, &redactor, f));
            assert!(std::fmt::write(&mut LimitedSink(remaining), format_args!("{display}")).is_err());
            assert!(std::fmt::write(&mut LimitedSink(remaining), format_args!("{debug}")).is_err());
        }
        let debug = std::fmt::from_fn(|f| RedactedDebug::fmt(&uri, &redactor, f));
        assert_eq!(debug.to_string(), uri.to_redacted_string(&redactor));
    }
}
