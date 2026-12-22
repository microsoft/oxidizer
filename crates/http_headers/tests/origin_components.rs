// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Retained Host and CORS-origin components without the external HTTP adapter.

use http_headers::sink::{EncodedValues, FieldSink, InsertError};
use http_headers::source::{FieldLines, FieldSource, MAX_CUSTOM_FIELD_BYTES};
use http_headers::{DecodeErrorKind, DecodeMode, Field, FieldName, FieldValue};

struct Values {
    name: &'static FieldName,
    values: Vec<FieldValue>,
}

impl Values {
    #[expect(clippy::unwrap_used, reason = "test fixtures must contain valid field values")]
    fn new(name: &'static FieldName, wire: &str) -> Self {
        Self {
            name,
            values: vec![FieldValue::try_from(wire).unwrap()],
        }
    }
}

impl FieldSource for Values {
    fn lines(&self, name: &'static FieldName) -> Option<FieldLines<'_>> {
        (name == self.name).then(|| FieldLines::from_slice(name, &self.values)).flatten()
    }
}

impl FieldSink for Values {
    fn set_values(&mut self, name: &'static FieldName, values: EncodedValues) -> Result<(), InsertError> {
        self.name = name;
        self.values = values.into_iter().collect();
        Ok(())
    }

    fn append_values(&mut self, name: &'static FieldName, values: EncodedValues) -> Result<(), InsertError> {
        assert_eq!(name, self.name);
        self.values.extend(values);
        Ok(())
    }

    fn remove_values(&mut self, name: &'static FieldName) {
        assert_eq!(name, self.name);
        self.values.clear();
    }
}

mod origin {
    use std::net::{Ipv4Addr, Ipv6Addr};

    use http_headers::headers::{
        AccessControlAllowOrigin, AccessControlAllowOriginKind, AccessControlAllowOriginOwned, OriginDomainView, OriginHost, OriginScheme,
    };

    use super::*;

    #[test]
    fn wildcard_null_and_origins_have_independent_structured_and_wire_values() {
        for (wire, expected) in [
            (" \t*\t ", AccessControlAllowOriginKind::Wildcard),
            ("\tnull ", AccessControlAllowOriginKind::Null),
        ] {
            let source = Values::new(&FieldName::AccessControlAllowOrigin, wire);
            let owned = <AccessControlAllowOrigin as Field>::owned(&source).unwrap().unwrap();
            let view = <AccessControlAllowOrigin as Field>::view(&source).unwrap().unwrap();
            assert_eq!(view.kind(), expected);
            assert_eq!(owned.kind(), expected);
            assert_eq!(owned.as_view().kind(), expected);
            assert_eq!(view.origin(), None);
            assert_eq!(owned.origin().unwrap(), None);
            assert_eq!(view.as_field_value().as_bytes(), wire.as_bytes());
            assert_eq!(owned.as_field_value().as_bytes(), wire.as_bytes());
        }
        assert_ne!(
            AccessControlAllowOriginOwned::wildcard(),
            AccessControlAllowOriginOwned::try_from(" * ").unwrap()
        );
        assert_ne!(
            AccessControlAllowOriginOwned::null(),
            AccessControlAllowOriginOwned::try_from(" null ").unwrap()
        );
    }

    #[test]
    fn all_schemes_expose_explicit_and_effective_ports_and_omit_default_ports() {
        for (scheme, prefix, default) in [
            (OriginScheme::Ftp, "ftp", 21),
            (OriginScheme::Http, "http", 80),
            (OriginScheme::Https, "https", 443),
            (OriginScheme::Ws, "ws", 80),
            (OriginScheme::Wss, "wss", 443),
        ] {
            assert_eq!(scheme.to_string(), prefix);
            for port in [None, Some(0), Some(8443), Some(u16::MAX)] {
                let wire = port.map_or_else(
                    || format!("{prefix}://example.com."),
                    |port| format!("{prefix}://example.com.:{port}"),
                );
                let source = Values::new(&FieldName::AccessControlAllowOrigin, &wire);
                let owned = <AccessControlAllowOrigin as Field>::owned(&source).unwrap().unwrap();
                let view = <AccessControlAllowOrigin as Field>::view(&source).unwrap().unwrap();
                let AccessControlAllowOriginKind::Origin(tuple) = owned.kind() else {
                    panic!("serialized origin was not retained");
                };
                assert_eq!(view.kind(), owned.kind());
                assert_eq!(owned.as_view().kind(), view.kind());
                assert_eq!(tuple.as_str(), wire);
                assert_eq!(tuple.to_string(), wire);
                assert_eq!(tuple.scheme(), scheme);
                assert_eq!(tuple.port(), port);
                assert_eq!(tuple.effective_port(), port.unwrap_or(default));
                let OriginHost::Domain(domain) = tuple.host() else {
                    panic!("origin domain was not retained");
                };
                assert_eq!(domain.as_str(), "example.com.");
                assert_eq!(domain.to_string(), "example.com.");
                assert_eq!(
                    AccessControlAllowOriginOwned::from_parts(scheme, tuple.host(), port).unwrap(),
                    owned
                );
            }

            let domain = OriginHost::Domain(OriginDomainView::new("example.com").unwrap());
            let typed = AccessControlAllowOriginOwned::from_parts(scheme, domain, Some(default)).unwrap();
            assert_eq!(typed.as_str().unwrap(), format!("{prefix}://example.com"));
            let AccessControlAllowOriginKind::Origin(tuple) = typed.kind() else {
                panic!("typed origin was not retained");
            };
            assert_eq!(tuple.port(), None);
            assert_eq!(tuple.effective_port(), default);
            assert_eq!(
                AccessControlAllowOriginOwned::try_from(format!("{prefix}://example.com:{default}"))
                    .unwrap_err()
                    .kind(),
                DecodeErrorKind::InvalidSyntax
            );
        }
    }

    #[test]
    fn ip_addresses_are_retained_and_typed_ipv6_uses_url_canonicalization() {
        let ipv4 = Ipv4Addr::new(192, 0, 2, 128);
        let ipv6 = ipv4.to_ipv6_mapped();
        for (wire, host) in [
            ("https://192.0.2.128:8443", OriginHost::Ipv4(ipv4)),
            ("https://192.0.2.128.:8443", OriginHost::Ipv4(ipv4)),
            ("https://[::ffff:c000:280]:8443", OriginHost::Ipv6(ipv6)),
            ("https://[::1]:8443", OriginHost::Ipv6(Ipv6Addr::LOCALHOST)),
        ] {
            let source = Values::new(&FieldName::AccessControlAllowOrigin, wire);
            let owned = <AccessControlAllowOrigin as Field>::owned(&source).unwrap().unwrap();
            let view = <AccessControlAllowOrigin as Field>::view(&source).unwrap().unwrap();
            let AccessControlAllowOriginKind::Origin(tuple) = owned.kind() else {
                panic!("IP origin was not retained");
            };
            assert_eq!(tuple.host(), host);
            assert_eq!(tuple.port(), Some(8443));
            assert_eq!(tuple.effective_port(), 8443);
            assert_eq!(view.kind(), owned.kind());
            assert_eq!(owned.as_field_value().as_bytes(), wire.as_bytes());
        }
        for (port, expected, explicit) in [
            (None, "https://192.0.2.128", None),
            (Some(443), "https://192.0.2.128", None),
            (Some(8443), "https://192.0.2.128:8443", Some(8443)),
        ] {
            let typed = AccessControlAllowOriginOwned::from_parts(OriginScheme::Https, OriginHost::Ipv4(ipv4), port).unwrap();
            assert_eq!(typed.as_str().unwrap(), expected);
            let AccessControlAllowOriginKind::Origin(tuple) = typed.kind() else {
                panic!("typed IPv4 origin was not retained");
            };
            assert_eq!(tuple.host(), OriginHost::Ipv4(ipv4));
            assert_eq!(tuple.port(), explicit);
            assert_eq!(tuple.effective_port(), explicit.unwrap_or(443));
            assert_eq!(typed, AccessControlAllowOriginOwned::try_from(expected).unwrap());
        }
        let typed = AccessControlAllowOriginOwned::from_parts(OriginScheme::Https, OriginHost::Ipv6(ipv6), Some(443)).unwrap();
        assert_eq!(typed.as_str().unwrap(), "https://[::ffff:c000:280]");
        assert_eq!(typed, AccessControlAllowOriginOwned::try_from("https://[::ffff:c000:280]").unwrap());
        let ties = Ipv6Addr::new(0x2001, 0, 0, 1, 0, 0, 1, 1);
        assert_eq!(
            AccessControlAllowOriginOwned::from_parts(OriginScheme::Http, OriginHost::Ipv6(ties), None)
                .unwrap()
                .as_str()
                .unwrap(),
            "http://[2001::1:0:0:1:1]"
        );
    }

    #[test]
    fn canonical_ipv6_ascii_boundaries_preserve_components_and_serialization() {
        for (literal, expected) in [
            ("::", Ipv6Addr::UNSPECIFIED),
            ("::1", Ipv6Addr::LOCALHOST),
            ("1:2:3:4:5:6:7:8", Ipv6Addr::new(1, 2, 3, 4, 5, 6, 7, 8)),
            ("2001::1:0:0:1:1", Ipv6Addr::new(0x2001, 0, 0, 1, 0, 0, 1, 1)),
            ("ffff:ffff:ffff:ffff:ffff:ffff:ffff:ffff", Ipv6Addr::from([u16::MAX; 8])),
        ] {
            let serialized = format!("https://[{literal}]:8443");
            let wire = format!(" \t{serialized}\t ");
            let source = Values::new(&FieldName::AccessControlAllowOrigin, &wire);
            let owned = <AccessControlAllowOrigin as Field>::owned(&source).unwrap().unwrap();
            let view = <AccessControlAllowOrigin as Field>::view(&source).unwrap().unwrap();
            let AccessControlAllowOriginKind::Origin(tuple) = view.kind() else {
                panic!("canonical IPv6 origin was not retained");
            };
            assert_eq!(tuple.host(), OriginHost::Ipv6(expected));
            assert_eq!(tuple.scheme(), OriginScheme::Https);
            assert_eq!(tuple.port(), Some(8443));
            assert_eq!(tuple.effective_port(), 8443);
            assert_eq!(tuple.as_str(), serialized);
            assert_eq!(owned.kind(), view.kind());
            assert_eq!(owned.as_field_value().as_bytes(), wire.as_bytes());
            assert_eq!(view.as_field_value().as_bytes(), wire.as_bytes());
            let typed = AccessControlAllowOriginOwned::from_parts(OriginScheme::Https, OriginHost::Ipv6(expected), Some(8443)).unwrap();
            assert_eq!(typed.as_str().unwrap(), serialized);
            assert_eq!(typed.kind(), view.kind());
        }
    }

    #[test]
    fn ipv6_ascii_bounds_do_not_change_noncanonical_or_utf8_errors() {
        for literal in [
            "",
            "ffff:ffff:ffff:ffff:ffff:ffff:ffff:ffff0",
            "0ffff:ffff:ffff:ffff:ffff:ffff:ffff:ffff",
            "ffff:ffff:ffff:ffff:ffff:ffff:ffff:ffff:",
            "ffff:ffff:ffff:ffff:ffff:ffff:ffff:ffff::",
            "0:0:0:0:0:0:0:1",
            "ABCD::1",
            "2001:0db8::1",
            "::ffff:192.0.2.1",
            "::1%eth0",
            "::1\t",
            "\u{e9}",
        ] {
            let wire = format!("https://[{literal}]:8443");
            let source = Values::new(&FieldName::AccessControlAllowOrigin, &wire);
            for mode in [DecodeMode::Strict, DecodeMode::Relaxed] {
                assert_eq!(
                    <AccessControlAllowOrigin as Field>::view_with(&source, mode).unwrap_err().kind(),
                    DecodeErrorKind::InvalidSyntax,
                    "{wire}"
                );
                assert_eq!(
                    <AccessControlAllowOrigin as Field>::owned_with(&source, mode).unwrap_err().kind(),
                    DecodeErrorKind::InvalidSyntax,
                    "{wire}"
                );
            }
        }
        for prefix in ["", "ffff:ffff:ffff:ffff:ffff:ffff:ffff:ffff"] {
            let mut wire = format!("https://[{prefix}").into_bytes();
            wire.push(0xff);
            wire.extend_from_slice(b"]:8443");
            let source = Values {
                name: &FieldName::AccessControlAllowOrigin,
                values: vec![FieldValue::from_bytes(&wire).unwrap()],
            };
            for mode in [DecodeMode::Strict, DecodeMode::Relaxed] {
                assert_eq!(
                    <AccessControlAllowOrigin as Field>::view_with(&source, mode).unwrap_err().kind(),
                    DecodeErrorKind::InvalidUtf8
                );
                assert_eq!(
                    <AccessControlAllowOrigin as Field>::owned_with(&source, mode).unwrap_err().kind(),
                    DecodeErrorKind::InvalidUtf8
                );
            }
        }
    }

    #[test]
    fn broader_host_grammar_and_noncanonical_origin_forms_remain_rejected() {
        for wire in [
            "custom://example.com",
            "file://example.com",
            "HTTPS://example.com",
            "https://Example.com",
            "https://münich.example",
            "https://example%20host",
            "https://exa_mple",
            "https://[v1.alpha]",
            "https://127.1",
            "https://1.2.3.4.5",
            "https://1.2.3.4.5.6",
            "https://192.168.001.1",
            "https://[2001:0db8::1]",
            "https://[2001:DB8::1]",
            "https://[::ffff:192.0.2.128]",
            "https://example.com:443",
            "https://example.com:01",
            "https://example.com:65536",
            "https://example.com:",
            "https://user@example.com",
            "https://example.com/",
            "https://example.com?q",
            "https://example.com#fragment",
        ] {
            let source = Values::new(&FieldName::AccessControlAllowOrigin, wire);
            for mode in [DecodeMode::Strict, DecodeMode::Relaxed] {
                assert_eq!(
                    <AccessControlAllowOrigin as Field>::view_with(&source, mode).unwrap_err().kind(),
                    DecodeErrorKind::InvalidSyntax,
                    "{wire}"
                );
                assert_eq!(
                    <AccessControlAllowOrigin as Field>::owned_with(&source, mode).unwrap_err().kind(),
                    DecodeErrorKind::InvalidSyntax,
                    "{wire}"
                );
            }
        }
        for domain in [
            "Example.com",
            "münich.example",
            "127.0.0.1",
            "-invalid",
            "a..b",
            "name%",
            "",
            "a".repeat(64).as_str(),
        ] {
            assert_eq!(OriginDomainView::new(domain).unwrap_err().kind(), DecodeErrorKind::InvalidSyntax);
        }
    }

    #[test]
    fn typed_construction_preserves_http_authority_length_boundaries() {
        for (last_label, accepted) in [(59, true), (60, false), (61, false)] {
            let domain = format!(
                "{}.{}.{}.{}",
                "a".repeat(63),
                "b".repeat(63),
                "c".repeat(63),
                "d".repeat(last_label)
            );
            let host = OriginHost::Domain(OriginDomainView::new(&domain).unwrap());
            let typed = AccessControlAllowOriginOwned::from_parts(OriginScheme::Https, host, Some(0));
            let parsed = AccessControlAllowOriginOwned::try_from(format!("https://{domain}:0"));
            if accepted {
                assert_eq!(typed.unwrap(), parsed.unwrap());
            } else {
                assert_eq!(typed.unwrap_err().kind(), DecodeErrorKind::InvalidSyntax);
                assert_eq!(parsed.unwrap_err().kind(), DecodeErrorKind::InvalidSyntax);
            }
            let default_port = AccessControlAllowOriginOwned::from_parts(OriginScheme::Https, host, Some(443)).unwrap();
            assert_eq!(
                default_port,
                AccessControlAllowOriginOwned::try_from(format!("https://{domain}")).unwrap()
            );
            let ftp = AccessControlAllowOriginOwned::from_parts(OriginScheme::Ftp, host, Some(0)).unwrap();
            assert_eq!(ftp, AccessControlAllowOriginOwned::try_from(format!("ftp://{domain}:0")).unwrap());
        }
    }

    #[test]
    fn whitespace_encoding_duplicate_errors_and_source_limits_are_preserved() {
        let wire = " \thttps://[2001:db8::1]:65535\t ";
        let mut source = Values::new(&FieldName::AccessControlAllowOrigin, wire);
        let owned = <AccessControlAllowOrigin as Field>::owned(&source).unwrap().unwrap();
        assert_eq!(
            <AccessControlAllowOrigin as Field>::view(&source).unwrap().unwrap().kind(),
            owned.kind()
        );
        let mut borrowed_sink = Values::new(&FieldName::AccessControlAllowOrigin, "*");
        <AccessControlAllowOrigin as Field>::view(&source)
            .unwrap()
            .unwrap()
            .insert_into(&mut borrowed_sink)
            .unwrap();
        assert_eq!(borrowed_sink.values, source.values);
        <AccessControlAllowOrigin as Field>::insert(&mut source, owned).unwrap();
        assert_eq!(source.values[0].as_bytes(), wire.as_bytes());
        source.values.push(source.values[0].clone());
        assert_eq!(
            <AccessControlAllowOrigin as Field>::view(&source).unwrap_err().kind(),
            DecodeErrorKind::UnexpectedMultipleValues
        );
        assert_eq!(
            <AccessControlAllowOrigin as Field>::owned(&source).unwrap_err().kind(),
            DecodeErrorKind::UnexpectedMultipleValues
        );
        if !cfg!(miri) {
            source.values = vec![FieldValue::try_from(format!("{}*", " ".repeat(MAX_CUSTOM_FIELD_BYTES - 1))).unwrap()];
            assert_eq!(
                <AccessControlAllowOrigin as Field>::view(&source).unwrap().unwrap().kind(),
                AccessControlAllowOriginKind::Wildcard
            );
            source.values = vec![FieldValue::try_from(format!("{}*", " ".repeat(MAX_CUSTOM_FIELD_BYTES))).unwrap()];
            assert_eq!(
                <AccessControlAllowOrigin as Field>::view(&source).unwrap_err().kind(),
                DecodeErrorKind::SourceLimitExceeded
            );
            assert_eq!(
                <AccessControlAllowOrigin as Field>::owned(&source).unwrap_err().kind(),
                DecodeErrorKind::SourceLimitExceeded
            );
        }
        source.values = vec![FieldValue::from_bytes(b"\xff").unwrap()];
        assert_eq!(
            <AccessControlAllowOrigin as Field>::view(&source).unwrap_err().kind(),
            DecodeErrorKind::InvalidUtf8
        );
        assert_eq!(
            <AccessControlAllowOrigin as Field>::owned(&source).unwrap_err().kind(),
            DecodeErrorKind::InvalidUtf8
        );
    }
}
