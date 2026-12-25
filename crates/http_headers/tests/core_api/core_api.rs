// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Public core API integration tests using downstream-defined headers.

use std::sync::LazyLock;

use http_headers::headers::{
    AcceptRanges, AcceptRangesOwned, Authorization, AuthorizationOwned, Basic, BasicCredentials, ContentLength, ContentLengthOwned,
    ContentType, ETag, ETagOwned, IfMatch, IfMatchOwned, IfNoneMatch, IfNoneMatchOwned, IfRange, IfRangeOwned, ReferrerPolicy,
    ReferrerPolicyOwned, ReferrerPolicyValue, SecWebSocketVersion, SecWebSocketVersionOwned, SetCookie, SetCookieOwned, UserAgent,
};
use http_headers::sink::{FieldSink, FieldSinkExt};
use http_headers::source::{FieldLines, FieldSource};
use http_headers::{DecodeError, DecodeErrorKind, Field, FieldName, FieldValue, FieldValueRef, SingleValueField};

use crate::TestMap;

static REQUEST_ID: LazyLock<FieldName> = LazyLock::new(|| FieldName::from_static("x-request-id"));
impl TestMap {
    fn new() -> Self {
        Self::default()
    }

    fn insert(&mut self, name: FieldName, value: FieldValue) {
        self.0.insert(name, vec![value]);
    }

    fn append(&mut self, name: FieldName, value: FieldValue) {
        self.0.entry(name).or_default().push(value);
    }
}

fn content_length_source(values: &[&'static str]) -> TestMap {
    let mut source = TestMap::new();
    for (index, value) in values.iter().copied().enumerate() {
        let value = FieldValue::from_static(value);
        if index == 0 {
            source.insert(FieldName::ContentLength, value);
        } else {
            source.append(FieldName::ContentLength, value);
        }
    }
    source
}

struct BorrowedSource<'a> {
    user_agent: [FieldValueRef<'a>; 1],
}

impl FieldSource for BorrowedSource<'_> {
    fn lines(&self, name: &'static FieldName) -> Option<FieldLines<'_>> {
        if name == &FieldName::UserAgent {
            FieldLines::from_borrowed(name, &self.user_agent)
        } else {
            None
        }
    }
}

#[test]
fn deferred_and_fluent_writes_work_with_downstream_sinks() {
    let mut compatibility = TestMap::new();
    compatibility
        .set_content_length(42)
        .expect("in-memory insertion succeeds")
        .set_content_type(ContentType::json())
        .expect("in-memory insertion succeeds");
    let dynamic_sink: &mut dyn FieldSink = &mut compatibility;
    dynamic_sink.remove_values(&FieldName::ContentLength);

    ContentType::json()
        .insert_into(&mut compatibility)
        .expect("in-memory insertion succeeds");
    compatibility.set_content_length(42).expect("in-memory insertion succeeds");

    let source = BorrowedSource {
        user_agent: [FieldValueRef::new(b"client/1")],
    };
    let view = UserAgent::view(&source).expect("valid user agent").expect("user agent is present");
    view.insert_into(&mut compatibility).expect("borrowed insertion succeeds");
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct RequestId(FieldValue);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct RequestIdView<'a>(FieldValueRef<'a>);

impl SingleValueField for RequestId {
    type View<'a> = RequestIdView<'a>;
    type Owned = Self;

    fn name() -> &'static FieldName {
        &REQUEST_ID
    }

    fn decode_view(value: FieldValueRef<'_>) -> Result<Self::View<'_>, DecodeError> {
        if value.as_bytes().is_empty() {
            Err(DecodeError::new(&REQUEST_ID, DecodeErrorKind::InvalidToken))
        } else {
            Ok(RequestIdView(value))
        }
    }

    fn decode_owned(value: FieldValue) -> Result<Self::Owned, DecodeError> {
        if value.as_bytes().is_empty() {
            Err(DecodeError::new(&REQUEST_ID, DecodeErrorKind::InvalidToken))
        } else {
            Ok(Self(value))
        }
    }

    fn as_field_value(value: &Self::Owned) -> &FieldValue {
        &value.0
    }

    fn into_field_value(value: Self::Owned) -> FieldValue {
        value.0
    }
}

#[test]
fn custom_source_decodes_references_into_external_storage() {
    let wire = b"client/1";
    let source = BorrowedSource {
        user_agent: [FieldValueRef::new(wire)],
    };

    assert_eq!(
        UserAgent::view(&source)
            .expect("valid user agent")
            .expect("user agent present")
            .as_bytes(),
        b"client/1"
    );
}

#[test]
fn insert_replaces_existing_single_and_repeated_values() {
    let mut map = TestMap::new();
    map.insert((*REQUEST_ID).clone(), FieldValue::from_static("old"));
    RequestId::insert(&mut map, RequestId(FieldValue::from_static("new"))).expect("header map has capacity");
    assert_eq!(map.get_all(&REQUEST_ID), [FieldValue::from_static("new")]);

    map.append(FieldName::SetCookie, FieldValue::from_static("stale=first"));
    map.append(FieldName::SetCookie, FieldValue::from_static("stale=second"));
    let mut replacement = SetCookieOwned::new();
    replacement.push_str("fresh=first").expect("valid Set-Cookie value");
    replacement.push_str("fresh=second").expect("valid Set-Cookie value");
    SetCookie::insert(&mut map, replacement).expect("header map has capacity");
    assert_eq!(
        map.get_all(&FieldName::SetCookie)
            .iter()
            .map(FieldValue::as_bytes)
            .collect::<Vec<_>>(),
        [b"fresh=first".as_slice(), b"fresh=second".as_slice()]
    );
}

#[test]
fn built_in_headers_expose_their_well_known_name() {
    fn assert_known<H: Field>(expected: &'static FieldName) {
        assert_eq!(H::name(), expected);
        assert_eq!(H::name().as_str(), expected.as_str());
        assert!(
            H::name().index().expect("a built-in header is well known") < FieldName::COUNT,
            "a well-known name addresses a slot directly"
        );
    }

    assert_known::<AcceptRanges>(&FieldName::AcceptRanges);
    assert_known::<Authorization<Basic>>(&FieldName::Authorization);
    assert_known::<ETag>(&FieldName::Etag);
    assert_known::<IfMatch>(&FieldName::IfMatch);
    assert_known::<IfNoneMatch>(&FieldName::IfNoneMatch);
    assert_known::<IfRange>(&FieldName::IfRange);
    assert_known::<ReferrerPolicy>(&FieldName::ReferrerPolicy);
    assert_known::<SecWebSocketVersion>(&FieldName::SecWebSocketVersion);
    assert_known::<SetCookie>(&FieldName::SetCookie);

    // A downstream header has no dense index, so it is resolved by name.
    assert_eq!(<RequestId as Field>::name().index(), None);
    assert_eq!(<RequestId as Field>::name().as_str(), "x-request-id");
}

#[test]
fn public_header_constructors_cover_success_and_rejection_paths() {
    let basic = AuthorizationOwned::<Basic>::basic(b"user", b"password").expect("valid credentials");
    assert_eq!(basic.encoded_credentials().expect("stored value is valid"), b"dXNlcjpwYXNzd29yZA==");

    ETagOwned::try_from_wire("\"revision\"").expect("quoted wire tag is valid");
    assert_eq!(
        ETagOwned::try_from_wire("revision").expect_err("wire tags require quotes").kind(),
        DecodeErrorKind::InvalidSyntax
    );

    let tag = ETagOwned::strong("revision").expect("valid tag");
    IfMatchOwned::from_tags([tag.clone()]).expect("nonempty tag list is valid");
    assert_eq!(
        IfMatchOwned::from_tags(Vec::<ETagOwned>::new())
            .expect_err("an empty tag list is invalid")
            .kind(),
        DecodeErrorKind::MissingValue
    );
    IfNoneMatchOwned::from_tags([tag.clone()]).expect("nonempty tag list is valid");
    assert_eq!(
        IfNoneMatchOwned::from_tags(Vec::<ETagOwned>::new())
            .expect_err("an empty tag list is invalid")
            .kind(),
        DecodeErrorKind::MissingValue
    );

    IfRangeOwned::entity_tag(tag).expect("strong entity tag is valid for If-Range");
    assert_eq!(
        IfRangeOwned::entity_tag(ETagOwned::weak("revision").expect("valid weak tag"))
            .expect_err("If-Range requires a strong tag")
            .kind(),
        DecodeErrorKind::InvalidSyntax
    );

    AcceptRangesOwned::from_units(["bytes", "items"]).expect("token range units are valid");
    assert_eq!(
        AcceptRangesOwned::from_units(["none", "bytes"])
            .expect_err("none cannot be combined with another unit")
            .kind(),
        DecodeErrorKind::InvalidSyntax
    );
    assert_eq!(
        AcceptRangesOwned::from_units(Vec::<String>::new())
            .expect_err("the unit list cannot be empty")
            .kind(),
        DecodeErrorKind::MissingValue
    );

    let policies = ReferrerPolicyOwned::new(ReferrerPolicyValue::NoReferrer).with_fallback(ReferrerPolicyValue::StrictOrigin);
    assert_eq!(
        policies.preferred().expect("fallback list is valid"),
        ReferrerPolicyValue::StrictOrigin
    );

    let versions = SecWebSocketVersionOwned::new(13).with_version(8);
    assert_eq!(versions.versions().collect::<Vec<_>>(), [8, 13]);
}

#[test]
fn credentials_release_excess_capacity() {
    let mut map = TestMap::new();
    Authorization::<Basic>::insert(
        &mut map,
        AuthorizationOwned::<Basic>::basic([b'a'; 64], b"").expect("valid credentials"),
    )
    .expect("header map has capacity");
    let authorization = Authorization::<Basic>::view(&map)
        .expect("valid credentials")
        .expect("authorization present");
    let mut credentials = BasicCredentials::with_retain_limit(8);
    authorization.extract(&mut credentials).expect("valid credentials");
    assert!(credentials.capacity() >= 64);
    credentials.clear();
    assert!(credentials.capacity() <= 8);
    assert!(credentials.username().is_empty());
    assert!(credentials.password().is_empty());
}

#[test]
fn credentials_can_release_or_retain_their_allocation() {
    let mut map = TestMap::new();
    Authorization::<Basic>::insert(
        &mut map,
        AuthorizationOwned::<Basic>::basic(b"user", b"password").expect("valid credentials"),
    )
    .expect("header map has capacity");
    let authorization = Authorization::<Basic>::view(&map)
        .expect("valid credentials")
        .expect("authorization present");

    let mut released = BasicCredentials::with_retain_limit(0);
    authorization.extract(&mut released).expect("valid credentials");
    released.clear();
    assert_eq!(released.capacity(), 0);

    let mut retained = BasicCredentials::with_retain_limit(usize::MAX);
    authorization.extract(&mut retained).expect("valid credentials");
    let capacity = retained.capacity();
    retained.clear();
    assert_eq!(retained.capacity(), capacity);
}

#[test]
fn content_length_formats_parses_and_inserts() {
    let value = ContentLengthOwned::new(42);
    assert_eq!(value.get(), 42);
    assert_eq!(value.to_string(), "42");
    assert_eq!(" \t42 ".parse::<ContentLengthOwned>(), Ok(value));
    assert_eq!(
        "42x".parse::<ContentLengthOwned>().expect_err("trailing data must fail").kind(),
        DecodeErrorKind::InvalidNumber
    );

    let mut source = TestMap::new();
    ContentLength::insert(&mut source, value).expect("in-memory insertion succeeds");
    assert_eq!(ContentLength::view(&source), Ok(Some(value)));
    assert_eq!(ContentLength::owned(&source), Ok(Some(value)));
    source.remove_values(&FieldName::ContentLength);
    assert_eq!(ContentLength::view(&source), Ok(None));
}

#[test]
fn content_length_decodes_single_repeated_and_missing_lines() {
    assert_eq!(
        ContentLength::view(&content_length_source(&[" 7\t"])),
        Ok(Some(ContentLengthOwned::new(7)))
    );
    assert_eq!(
        ContentLength::view(&content_length_source(&["7, 7", " 7 ", "7,7", "7"])),
        Ok(Some(ContentLengthOwned::new(7)))
    );

    for values in [&["7,8"][..], &["7", "8"], &[","]] {
        ContentLength::view(&content_length_source(values)).expect_err("inconsistent or empty content lengths are invalid");
    }

    assert_eq!(
        ContentLength::view(&content_length_source(&[""]))
            .expect_err("empty value is invalid")
            .kind(),
        DecodeErrorKind::InvalidNumber
    );
}
