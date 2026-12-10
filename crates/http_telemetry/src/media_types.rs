// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! The media types whose bodies the layer logs.

use std::fmt;
use std::sync::Arc;

use http::HeaderMap;
use http::header::{CONTENT_ENCODING, CONTENT_TYPE};
use http_headers::headers::{MediaRange, MediaRangeKind};

use crate::interner::intern;

/// A configured media type is not valid.
#[ohno::error]
#[display("'{entry}' is not a media type")]
pub struct MediaTypeError {
    entry: String,
}

/// A media type whose bodies a layer logs, such as `application/json`.
///
/// It names one type and one subtype, so `json` and `text/*` are not media types. With the feature `serde`, it is
/// written and read as text, and text that is not a media type fails to load.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct MediaType(MediaRange<'static>);

impl MediaType {
    /// Creates the media type that `text` names, such as `application/json`.
    ///
    /// # Errors
    ///
    /// Returns an error if `text` is not a media type, such as `json` or `text/*`.
    pub fn new(text: impl AsRef<str>) -> Result<Self, MediaTypeError> {
        let text = intern(text.as_ref());
        media_range(text)
            .filter(|range| range.kind() == MediaRangeKind::Exact)
            .map(Self)
            .ok_or_else(|| MediaTypeError::new(text))
    }
}

impl fmt::Display for MediaType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

#[cfg(any(feature = "serde", test))]
impl serde::Serialize for MediaType {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

#[cfg(any(feature = "serde", test))]
impl<'de> serde::Deserialize<'de> for MediaType {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Self::new(<String as serde::Deserialize>::deserialize(deserializer)?).map_err(serde::de::Error::custom)
    }
}

/// The media types whose bodies the layer logs.
#[derive(Debug, Clone, Default)]
pub(crate) struct MediaTypes(Arc<[MediaRange<'static>]>);

impl MediaTypes {
    pub(crate) fn parse(entries: impl IntoIterator<Item = impl AsRef<str>>) -> Result<Self, MediaTypeError> {
        entries
            .into_iter()
            .map(|entry| MediaType::new(entry).map(|media_type| media_type.0))
            .collect::<Result<_, MediaTypeError>>()
            .map(Self)
    }

    pub(crate) fn from_media_types(media_types: &[MediaType]) -> Self {
        Self(media_types.iter().map(|media_type| media_type.0).collect())
    }

    /// Whether the types cover the `Content-Type` of `headers`, and `headers` name no content coding other than
    /// `identity`.
    pub(crate) fn matches(&self, headers: &HeaderMap) -> bool {
        if self.0.is_empty() {
            return false;
        }
        let Some(range) = headers.get(CONTENT_TYPE).and_then(|value| media_range(value.to_str().ok()?)) else {
            return false;
        };
        let (type_, subtype) = (range.type_().as_str(), range.subtype().as_str());
        let covered = self
            .0
            .iter()
            .any(|entry| entry.type_().eq_ignore_ascii_case(type_) && entry.subtype().eq_ignore_ascii_case(subtype))
            || type_.eq_ignore_ascii_case("text")
            || (type_.eq_ignore_ascii_case("application")
                && subtype
                    .rsplit_once('+')
                    .is_some_and(|(_, suffix)| suffix.eq_ignore_ascii_case("json") || suffix.eq_ignore_ascii_case("xml")));
        covered
            && headers
                .get_all(CONTENT_ENCODING)
                .iter()
                .flat_map(|value| value.as_bytes().split(|byte| *byte == b','))
                .map(<[u8]>::trim_ascii)
                // RFC 9110 section 5.6.1.2 requires recipients to ignore empty members that result from combined headers.
                .filter(|coding| !coding.is_empty())
                .all(|coding| coding.eq_ignore_ascii_case(b"identity"))
    }
}

/// The type and the subtype of the media type `text`, without its parameters.
fn media_range(text: &str) -> Option<MediaRange<'_>> {
    let essence = text.split_once(';').map_or(text, |(essence, _)| essence);
    // #[gamma::skip(collection.reverse_array, tag = "equivalent", reason = "The characters to trim are a set, so their order is not observable.")]
    MediaRange::parse(essence.trim_matches([' ', '\t'])).ok()
}
