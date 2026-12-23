// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::fmt;

use super::content_coding::ContentCoding;
use super::negotiation_members::{append_weight, checked_len, weight_len, weighted_parts};
use super::quality::QualityView;
use crate::headers::shared::WireBuf;
use crate::{DecodeError, FieldName};

/// One validated Accept-Encoding preference with retained coding and quality.
///
/// Wildcard, identity and extension codings remain distinct. No implicit
/// identity entry, sorting or codec selection is performed.
///
/// # Examples
///
/// ```rust
/// use http_headers::headers::{
///     AcceptEncodingEntry, ContentCoding, ContentCodingKind, QualityView,
/// };
///
/// let entry = AcceptEncodingEntry::new(ContentCoding::parse("zstd")?, Some(QualityView::ONE))?;
/// assert_eq!(entry.coding().kind(), ContentCodingKind::Zstd);
/// assert_eq!(entry.quality(), QualityView::ONE);
/// # Ok::<(), http_headers::DecodeError>(())
/// ```
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct AcceptEncodingEntry<'a> {
    coding: ContentCoding<'a>,
    quality: Option<QualityView<'a>>,
}

impl<'a> AcceptEncodingEntry<'a> {
    /// Constructs a coding preference without revalidating its components.
    ///
    /// # Errors
    ///
    /// Returns an error if its serialized size exceeds
    /// [`MAX_CUSTOM_FIELD_BYTES`](crate::source::MAX_CUSTOM_FIELD_BYTES).
    pub fn new(coding: ContentCoding<'a>, quality: Option<QualityView<'a>>) -> Result<Self, DecodeError> {
        let entry = Self { coding, quality };
        entry.encoded_len()?;
        Ok(entry)
    }

    pub(super) fn from_validated(bytes: &'a [u8]) -> Self {
        let (coding, quality) = weighted_parts(bytes);
        Self {
            coding: ContentCoding::from_validated(coding),
            quality,
        }
    }

    /// Returns the retained coding classification and original token.
    #[must_use]
    pub const fn coding(self) -> ContentCoding<'a> {
        self.coding
    }

    /// Returns the exact quality, defaulting to one when `q` was omitted.
    #[must_use]
    pub const fn quality(self) -> QualityView<'a> {
        match self.quality {
            Some(quality) => quality,
            None => QualityView::ONE,
        }
    }

    /// Returns only an explicitly supplied quality.
    #[must_use]
    pub const fn explicit_quality(self) -> Option<QualityView<'a>> {
        self.quality
    }

    pub(super) fn encoded_len(&self) -> Result<usize, DecodeError> {
        // #[gamma::skip(collection.reverse_array, tag = "equivalent", reason = "The components are nonnegative checked summands with one shared overflow error, so their order cannot change success or the total")]
        checked_len([self.coding.as_str().len(), weight_len(self.quality)], &FieldName::AcceptEncoding)
    }

    pub(super) fn append_to(&self, bytes: &mut WireBuf) {
        bytes.push_str(self.coding.as_str());
        append_weight(bytes, self.quality);
    }
}

impl fmt::Display for AcceptEncodingEntry<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.coding.fmt(f)?;
        if let Some(quality) = self.quality {
            write!(f, ";q={quality}")?;
        }
        Ok(())
    }
}
