// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::hash::{Hash, Hasher};
use std::iter::{self, FusedIterator};
use std::slice;

use super::negotiation_token::NegotiationToken;
use super::shared::{QuotedItems, invalid_syntax, valid_parameter_value};
use crate::headers::shared::WireBuf;
use crate::{DecodeError, FieldName, validate};

/// A validated token or quoted negotiation parameter value.
///
/// Values are bytes, not necessarily UTF-8. Equality and hashing preserve the
/// raw spelling; use [`decoded_bytes()`](Self::decoded_bytes) to compare
/// unescaped bytes.
///
/// # Examples
///
/// ```rust
/// use http_headers::headers::NegotiationParameterValue;
///
/// let value = NegotiationParameterValue::parse(br#""a\"b""#)?;
/// assert!(value.is_quoted());
/// assert_eq!(value.to_decoded_bytes(), b"a\"b");
/// # Ok::<(), http_headers::DecodeError>(())
/// ```
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct NegotiationParameterValue<'a> {
    raw: &'a [u8],
    contents: &'a [u8],
    quoted: bool,
}

impl<'a> NegotiationParameterValue<'a> {
    /// Validates the raw token or quoted-string spelling.
    ///
    /// # Errors
    ///
    /// Returns an error for invalid quoting, escapes, controls or token bytes.
    pub fn parse(raw: &'a [u8]) -> Result<Self, DecodeError> {
        if !valid_parameter_value(raw) {
            return Err(invalid_syntax(&FieldName::Accept));
        }
        Ok(Self::from_validated(raw))
    }

    fn from_validated(raw: &'a [u8]) -> Self {
        // #[gamma::skip(iter.first_to_last, tag = "equivalent", reason = "Validated quoted strings both start and end with quotes, while valid unquoted tokens contain no quote")]
        let quoted = raw.first() == Some(&b'"');
        let contents = if quoted { &raw[1..raw.len() - 1] } else { raw };
        Self { raw, contents, quoted }
    }

    /// Returns the original spelling, including quotes and backslashes.
    #[must_use]
    pub const fn raw_bytes(self) -> &'a [u8] {
        self.raw
    }

    /// Whether the wire value was a quoted string rather than a token.
    #[must_use]
    pub const fn is_quoted(self) -> bool {
        self.quoted
    }

    /// Iterates decoded bytes without allocating or interpreting them as UTF-8.
    ///
    /// Quoted-pair backslashes are removed. Each new iterator traverses the
    /// value again; the parameter name and value boundaries are retained.
    #[must_use]
    pub fn decoded_bytes(self) -> impl FusedIterator<Item = u8> + 'a {
        let mut bytes = self.contents.iter().copied();
        iter::from_fn(move || Self::next_decoded(&mut bytes, self.quoted)).fuse()
    }

    fn next_decoded(bytes: &mut impl Iterator<Item = u8>, quoted: bool) -> Option<u8> {
        let byte = bytes.next()?;
        // #[gamma::skip(logical.and_remove_left, tag = "equivalent", reason = "An unquoted validated token cannot contain a backslash, so encountering backslash already proves this is a quoted value")]
        Some(if quoted && byte == b'\\' {
            bytes.next().expect("validated quoted pairs always contain an escaped byte")
        } else {
            byte
        })
    }

    /// Explicitly allocates the unescaped byte value.
    #[must_use]
    pub fn to_decoded_bytes(self) -> Vec<u8> {
        self.decoded_bytes().collect()
    }
}

/// A validated negotiation parameter name and optional byte-valued value.
///
/// An absent value is permitted for Accept extensions, but not media
/// parameters. [`AcceptEntry::new`](super::accept_entry::AcceptEntry::new)
/// validates that distinction and reserves the `q` name.
///
/// # Examples
///
/// ```rust
/// use http_headers::headers::{
///     NegotiationParameter, NegotiationParameterValue, NegotiationToken,
/// };
///
/// let param = NegotiationParameter::new(
///     NegotiationToken::new("level")?,
///     Some(NegotiationParameterValue::parse(b"1")?),
/// );
/// assert_eq!(param.name().as_str(), "level");
/// assert!(param.value().is_some());
/// # Ok::<(), http_headers::DecodeError>(())
/// ```
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct NegotiationParameter<'a> {
    name: NegotiationToken<'a>,
    value: Option<NegotiationParameterValue<'a>>,
}

impl<'a> NegotiationParameter<'a> {
    /// Combines a validated name and optional validated value.
    #[must_use]
    pub const fn new(name: NegotiationToken<'a>, value: Option<NegotiationParameterValue<'a>>) -> Self {
        Self { name, value }
    }

    pub(super) fn from_validated(bytes: &'a [u8]) -> Self {
        let (name, value) = match bytes.iter().position(|byte| *byte == b'=') {
            Some(equals) => (
                validate::trim_ows(&bytes[..equals]),
                Some(NegotiationParameterValue::from_validated(validate::trim_ows(&bytes[equals + 1..]))),
            ),
            None => (bytes, None),
        };
        Self {
            name: NegotiationToken::from_validated(name),
            value,
        }
    }

    /// Returns the case-insensitive name token with original spelling.
    #[must_use]
    pub const fn name(self) -> NegotiationToken<'a> {
        self.name
    }

    /// Returns the value, distinguishing a bare extension from `name=""`.
    #[must_use]
    pub const fn value(self) -> Option<NegotiationParameterValue<'a>> {
        self.value
    }

    pub(super) fn encoded_len(self) -> usize {
        self.name.as_str().len() + self.value.map_or(0, |value| 1 + value.raw.len())
    }

    pub(super) fn append_to(self, bytes: &mut WireBuf) {
        bytes.push(b';');
        bytes.push_str(self.name.as_str());
        if let Some(value) = self.value {
            bytes.push(b'=');
            bytes.push_bytes(value.raw);
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) enum ParameterSource<'a> {
    Wire(&'a [u8]),
    Components(&'a [NegotiationParameter<'a>]),
}

impl<'a> ParameterSource<'a> {
    pub(super) fn iter(self) -> NegotiationParameters<'a> {
        let repr = match self {
            Self::Wire([]) => ParameterIterator::Empty,
            Self::Wire(bytes) => ParameterIterator::Wire(QuotedItems::semicolon(bytes, &FieldName::Accept)),
            Self::Components(parameters) => ParameterIterator::Components(parameters.iter()),
        };
        NegotiationParameters { repr }
    }
}

impl PartialEq for ParameterSource<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.iter().eq(other.iter())
    }
}

impl Eq for ParameterSource<'_> {}

impl Hash for ParameterSource<'_> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        let mut count = 0_usize;
        for parameter in self.iter() {
            parameter.hash(state);
            count += 1;
        }
        count.hash(state);
    }
}

/// Allocation-free traversal of media parameters or Accept extensions.
///
/// Order and duplicates are preserved. Each item retains its component
/// boundaries, so its getters do not repeat parameter parsing.
///
/// # Examples
///
/// ```rust
/// use http_headers::headers::{AcceptOwned, NegotiationParameters};
///
/// let accept = AcceptOwned::try_from("text/html; level=1; q=0.9")?;
/// let entry = accept.entries().next().expect("expected media range");
/// let params: NegotiationParameters<'_> = entry.parameters();
/// assert_eq!(params.count(), 1);
/// # Ok::<(), http_headers::DecodeError>(())
/// ```
#[derive(Debug)]
pub struct NegotiationParameters<'a> {
    repr: ParameterIterator<'a>,
}

#[derive(Debug)]
enum ParameterIterator<'a> {
    Empty,
    Wire(QuotedItems<'a>),
    Components(slice::Iter<'a, NegotiationParameter<'a>>),
}

impl<'a> Iterator for NegotiationParameters<'a> {
    type Item = NegotiationParameter<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        match &mut self.repr {
            ParameterIterator::Empty => None,
            ParameterIterator::Components(parameters) => parameters.next().copied(),
            ParameterIterator::Wire(parameters) => parameters
                .next()
                .map(|parameter| NegotiationParameter::from_validated(parameter.expect("header decoding validated every parameter"))),
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        match &self.repr {
            ParameterIterator::Empty => (0, Some(0)),
            ParameterIterator::Components(parameters) => parameters.size_hint(),
            ParameterIterator::Wire(parameters) => parameters.size_hint(),
        }
    }
}

impl FusedIterator for NegotiationParameters<'_> {}
