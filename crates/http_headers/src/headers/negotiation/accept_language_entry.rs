// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::fmt;

use super::language_range::LanguageRange;
use super::negotiation_members::{append_weight, checked_len, weight_len, weighted_parts};
use super::quality::QualityView;
use crate::headers::shared::WireBuf;
use crate::{DecodeError, FieldName};

/// One validated Accept-Language preference with retained range and quality.
///
/// The basic language-range grammar does not perform locale selection,
/// normalization or fallback. Missing quality remains distinct from `q=1`.
///
/// # Examples
///
/// ```rust
/// use http_headers::headers::{AcceptLanguageEntry, LanguageRange, QualityView};
///
/// let entry = AcceptLanguageEntry::new(LanguageRange::parse("en-US")?, None)?;
/// assert_eq!(entry.range().primary().map(|t| t.as_str()), Some("en"));
/// assert_eq!(entry.quality(), QualityView::ONE);
/// # Ok::<(), http_headers::DecodeError>(())
/// ```
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct AcceptLanguageEntry<'a> {
    range: LanguageRange<'a>,
    quality: Option<QualityView<'a>>,
}

impl<'a> AcceptLanguageEntry<'a> {
    /// Constructs a language preference from validated components.
    ///
    /// # Errors
    ///
    /// Returns an error if its serialized size exceeds
    /// [`MAX_CUSTOM_FIELD_BYTES`](crate::source::MAX_CUSTOM_FIELD_BYTES).
    pub fn new(range: LanguageRange<'a>, quality: Option<QualityView<'a>>) -> Result<Self, DecodeError> {
        let entry = Self { range, quality };
        entry.encoded_len()?;
        Ok(entry)
    }

    pub(super) fn from_validated(bytes: &'a [u8]) -> Self {
        let (range, quality) = weighted_parts(bytes);
        Self {
            range: LanguageRange::from_validated(range),
            quality,
        }
    }

    /// Returns the validated basic language range.
    #[must_use]
    pub const fn range(self) -> LanguageRange<'a> {
        self.range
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
        checked_len([self.range.as_str().len(), weight_len(self.quality)], &FieldName::AcceptLanguage)
    }

    pub(super) fn append_to(&self, bytes: &mut WireBuf) {
        bytes.push_str(self.range.as_str());
        append_weight(bytes, self.quality);
    }
}

impl fmt::Display for AcceptLanguageEntry<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.range.fmt(f)?;
        if let Some(quality) = self.quality {
            write!(f, ";q={quality}")?;
        }
        Ok(())
    }
}
