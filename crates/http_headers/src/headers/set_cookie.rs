// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Opaque repeated `Set-Cookie` field-line storage.

use std::iter::FusedIterator;
use std::str::FromStr;
use std::{fmt, slice, vec};

use super::shared::{FieldLinesIter, short_type_name};
use crate::sink::{FieldSink, InsertError, InsertErrorKind};
use crate::source::{FieldLines, FieldSource};
use crate::{DecodeError, Field, FieldName, FieldValue, FieldValueRef};

/// Defines the `Set-Cookie` header.
///
/// # Specification
///
/// Defined by [RFC 6265 section 4.1](https://www.rfc-editor.org/rfc/rfc6265#section-4.1).
///
/// # Examples
///
/// ```rust
/// # #[cfg(feature = "http")]
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use http::HeaderMap;
/// use http_headers::Field;
/// use http_headers::headers::{SetCookie, SetCookieOwned};
///
/// let mut map = HeaderMap::new();
/// let mut cookies = SetCookieOwned::new();
/// cookies.push_str("session=abc123; Path=/; HttpOnly; Secure")?;
/// SetCookie::insert(&mut map, cookies)?;
/// assert!(SetCookie::view(&map)?.is_some());
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// # }
/// # #[cfg(not(feature = "http"))]
/// # fn main() {}
/// ```
#[derive(Debug)]
pub struct SetCookie {
    _private: (),
}

/// Owned value for the `Set-Cookie` header.
///
/// # Specification
///
/// Defined by [RFC 6265 section 4.1].
///
/// # Examples
///
/// ```rust
/// let mut cookies = http_headers::headers::SetCookieOwned::new();
/// cookies.push_str("session=abc123; Path=/; HttpOnly; Secure")?;
/// assert_eq!(cookies.len(), 1);
/// # Ok::<(), http_headers::DecodeError>(())
/// ```
///
/// [RFC 6265 section 4.1]: https://www.rfc-editor.org/rfc/rfc6265#section-4.1
#[derive(Clone, Eq, Hash, PartialEq)]
pub struct SetCookieOwned {
    values: FieldLinesIter,
}

/// Borrowed value for the `Set-Cookie` header.
///
/// # Examples
///
/// ```
/// # #[cfg(feature = "http")]
/// # fn main() -> Result<(), http_headers::DecodeError> {
/// use http::HeaderMap;
/// use http_headers::Field;
/// use http_headers::headers::{SetCookie, SetCookieView};
///
/// let mut map = HeaderMap::new();
/// map.append(
///     http::header::SET_COOKIE,
///     http::HeaderValue::from_static("id=a3fWa; Max-Age=2592000; Secure; HttpOnly"),
/// );
/// let cookies: SetCookieView<'_> = SetCookie::view(&map)?.expect("present");
/// assert_eq!(cookies.len(), 1);
/// # Ok::<(), http_headers::DecodeError>(())
/// # }
/// # #[cfg(not(feature = "http"))]
/// # fn main() {}
/// ```
pub struct SetCookieView<'a> {
    values: FieldLines<'a>,
}

impl fmt::Debug for SetCookieOwned {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SetCookieOwned").field("value_count", &self.values.len()).finish()
    }
}

impl fmt::Debug for SetCookieView<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SetCookieView").field("value_count", &self.values.len()).finish()
    }
}

/// Borrowed iterator over the field values stored in [`SetCookieOwned`].
///
/// # Examples
///
/// ```rust
/// use http_headers::headers::{SetCookieIter, SetCookieOwned};
///
/// let mut cookies = SetCookieOwned::new();
/// cookies.push_str("a=1")?;
/// let mut iter: SetCookieIter<'_> = cookies.iter();
/// assert_eq!(iter.len(), 1);
/// assert_eq!(iter.next().map(|v| v.as_bytes()), Some(b"a=1".as_slice()));
/// # Ok::<(), http_headers::DecodeError>(())
/// ```
#[derive(Clone)]
pub struct SetCookieIter<'a>(slice::Iter<'a, FieldValue>);

impl fmt::Debug for SetCookieIter<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct(short_type_name(std::any::type_name::<Self>()))
            .field("remaining", &self.0.len())
            .finish()
    }
}

impl<'a> Iterator for SetCookieIter<'a> {
    type Item = &'a FieldValue;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        self.0.next()
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.0.size_hint()
    }

    #[inline]
    fn nth(&mut self, n: usize) -> Option<Self::Item> {
        self.0.nth(n)
    }
}

impl DoubleEndedIterator for SetCookieIter<'_> {
    #[inline]
    fn next_back(&mut self) -> Option<Self::Item> {
        self.0.next_back()
    }

    #[inline]
    fn nth_back(&mut self, n: usize) -> Option<Self::Item> {
        self.0.nth_back(n)
    }
}

impl ExactSizeIterator for SetCookieIter<'_> {
    #[inline]
    fn len(&self) -> usize {
        self.0.len()
    }
}

impl FusedIterator for SetCookieIter<'_> {}

/// Mutable borrowed iterator over the field values stored in [`SetCookieOwned`].
///
/// # Examples
///
/// ```rust
/// use http_headers::headers::{SetCookieIterMut, SetCookieOwned};
/// use http_headers::{FieldSensitivity, FieldValue};
///
/// let mut cookies = SetCookieOwned::new();
/// cookies.push_str("a=1")?;
/// {
///     let mut iter: SetCookieIterMut<'_> = cookies.iter_mut();
///     assert_eq!(iter.len(), 1);
///     let replacement =
///         FieldValue::from_static("a=2").with_sensitivity(FieldSensitivity::Sensitive);
///     iter.for_each(|cookie| *cookie = replacement.clone());
/// }
/// assert_eq!(
///     cookies.iter().next().map(FieldValue::as_bytes),
///     Some(b"a=2".as_slice())
/// );
/// assert!(cookies.iter().next().is_some_and(FieldValue::is_sensitive));
/// # Ok::<(), http_headers::DecodeError>(())
/// ```
pub struct SetCookieIterMut<'a>(slice::IterMut<'a, FieldValue>);

impl fmt::Debug for SetCookieIterMut<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct(short_type_name(std::any::type_name::<Self>()))
            .field("remaining", &self.0.len())
            .finish()
    }
}

impl<'a> Iterator for SetCookieIterMut<'a> {
    type Item = &'a mut FieldValue;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        self.0.next()
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.0.size_hint()
    }

    #[inline]
    fn nth(&mut self, n: usize) -> Option<Self::Item> {
        self.0.nth(n)
    }
}

impl DoubleEndedIterator for SetCookieIterMut<'_> {
    #[inline]
    fn next_back(&mut self) -> Option<Self::Item> {
        self.0.next_back()
    }

    #[inline]
    fn nth_back(&mut self, n: usize) -> Option<Self::Item> {
        self.0.nth_back(n)
    }
}

impl ExactSizeIterator for SetCookieIterMut<'_> {
    #[inline]
    fn len(&self) -> usize {
        self.0.len()
    }
}

impl FusedIterator for SetCookieIterMut<'_> {}

/// Backing iterator for [`SetCookieIntoIter`].
///
/// `One(None)` represents an empty iterator and `One(Some(_))` represents a
/// single remaining value without heap allocation; both `next` and `next_back`
/// consume that slot with `Option::take`, transitioning a singleton to empty.
enum SetCookieIntoIterInner {
    One(Option<FieldValue>),
    Many(vec::IntoIter<FieldValue>),
}

/// Owning iterator over the field values stored in [`SetCookieOwned`].
///
/// # Examples
///
/// ```rust
/// use http_headers::FieldValue;
/// use http_headers::headers::{SetCookieIntoIter, SetCookieOwned};
///
/// let mut cookies = SetCookieOwned::new();
/// cookies.push_str("a=1")?;
/// let mut iter: SetCookieIntoIter = cookies.into_iter();
/// assert_eq!(iter.len(), 1);
/// assert_eq!(
///     iter.next().as_ref().map(FieldValue::as_bytes),
///     Some(b"a=1".as_slice())
/// );
/// # Ok::<(), http_headers::DecodeError>(())
/// ```
pub struct SetCookieIntoIter(SetCookieIntoIterInner);

impl fmt::Debug for SetCookieIntoIter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct(short_type_name(std::any::type_name::<Self>()))
            .field("remaining", &self.len())
            .finish()
    }
}

impl Iterator for SetCookieIntoIter {
    type Item = FieldValue;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        match &mut self.0 {
            SetCookieIntoIterInner::One(value) => value.take(),
            SetCookieIntoIterInner::Many(iter) => iter.next(),
        }
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        match &self.0 {
            SetCookieIntoIterInner::One(value) => {
                let len = usize::from(value.is_some());
                (len, Some(len))
            }
            SetCookieIntoIterInner::Many(iter) => iter.size_hint(),
        }
    }
}

impl DoubleEndedIterator for SetCookieIntoIter {
    #[inline]
    fn next_back(&mut self) -> Option<Self::Item> {
        match &mut self.0 {
            SetCookieIntoIterInner::One(value) => value.take(),
            SetCookieIntoIterInner::Many(iter) => iter.next_back(),
        }
    }
}

impl ExactSizeIterator for SetCookieIntoIter {
    #[inline]
    fn len(&self) -> usize {
        match &self.0 {
            SetCookieIntoIterInner::One(value) => usize::from(value.is_some()),
            SetCookieIntoIterInner::Many(iter) => iter.len(),
        }
    }
}

impl FusedIterator for SetCookieIntoIter {}

impl SetCookieOwned {
    /// Creates an empty collection.
    ///
    /// # Examples
    ///
    /// ```rust
    /// assert!(http_headers::headers::SetCookieOwned::new().is_empty());
    /// ```
    #[must_use]
    pub fn new() -> Self {
        Self {
            values: FieldLinesIter::empty(),
        }
    }

    /// Adds one nonempty HTTP field value.
    ///
    /// This method does not parse RFC 6265 cookie grammar. Callers that include
    /// untrusted data must encode it before constructing the field value;
    /// delimiters such as `;` are accepted as opaque cookie attributes.
    ///
    /// # Errors
    ///
    /// Returns an error when the value is empty.
    ///
    /// # Examples
    ///
    /// ```rust
    /// let mut cookies = http_headers::headers::SetCookieOwned::new();
    /// cookies.push(http_headers::FieldValue::from_static("a=1"))?;
    /// assert_eq!(cookies.len(), 1);
    /// # Ok::<(), http_headers::DecodeError>(())
    /// ```
    pub fn push(&mut self, mut value: FieldValue) -> Result<(), DecodeError> {
        validate(value.as_field_value_ref())?;
        value.set_sensitive(true);
        self.values.push(value);
        Ok(())
    }

    /// Adds one nonempty cookie string as an opaque field value.
    ///
    /// This method does not parse RFC 6265 cookie grammar. Callers that include
    /// untrusted data must encode it before interpolation; `;` and `=` are
    /// accepted because they are meaningful cookie delimiters.
    ///
    /// # Errors
    ///
    /// Returns an error when the string is not a valid nonempty field value.
    ///
    /// # Examples
    ///
    /// ```rust
    /// let mut cookies = http_headers::headers::SetCookieOwned::new();
    /// cookies.push_str("a=1; HttpOnly")?;
    /// assert_eq!(cookies.len(), 1);
    /// # Ok::<(), http_headers::DecodeError>(())
    /// ```
    pub fn push_str(&mut self, value: impl AsRef<str>) -> Result<(), DecodeError> {
        let value = match FieldValue::from_str(value.as_ref()) {
            Ok(value) => value,
            Err(_invalid) => return Err(super::invalid_syntax(&FieldName::SetCookie)),
        };
        self.push(value)
    }

    /// Iterates the stored field values.
    ///
    /// # Examples
    ///
    /// ```rust
    /// let mut cookies = http_headers::headers::SetCookieOwned::new();
    /// cookies.push_str("a=1")?;
    /// assert!(cookies.iter().any(|cookie| cookie == "a=1"));
    /// # Ok::<(), http_headers::DecodeError>(())
    /// ```
    pub fn iter(&self) -> SetCookieIter<'_> {
        SetCookieIter(self.values.iter())
    }

    /// Mutably iterates the stored field values.
    ///
    /// Each value must remain nonempty for later insertion to succeed.
    /// Insertion restores the sensitive marker on every value.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use http_headers::FieldSensitivity;
    ///
    /// let mut cookies = http_headers::headers::SetCookieOwned::new();
    /// cookies.push_str("a=1")?;
    /// cookies
    ///     .iter_mut()
    ///     .for_each(|cookie| cookie.set_sensitivity(FieldSensitivity::Sensitive));
    /// # Ok::<(), http_headers::DecodeError>(())
    /// ```
    pub fn iter_mut(&mut self) -> SetCookieIterMut<'_> {
        SetCookieIterMut(self.values.iter_mut())
    }

    /// Returns the number of cookie field values.
    ///
    /// # Examples
    ///
    /// ```rust
    /// let mut cookies = http_headers::headers::SetCookieOwned::new();
    /// cookies.push_str("a=1")?;
    /// assert_eq!(cookies.len(), 1);
    /// # Ok::<(), http_headers::DecodeError>(())
    /// ```
    #[must_use]
    pub fn len(&self) -> usize {
        self.values.len()
    }

    /// Returns whether no cookie field values are stored.
    ///
    /// # Examples
    ///
    /// ```rust
    /// assert!(http_headers::headers::SetCookieOwned::new().is_empty());
    /// ```
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    pub(crate) fn into_sensitive_encoded_values(self) -> Result<crate::sink::EncodedValues, InsertError> {
        Ok(match self.values {
            FieldLinesIter::Empty => crate::sink::EncodedValues::new(),
            FieldLinesIter::One(mut value) => {
                if value.is_empty() {
                    return Err(InsertError::new(InsertErrorKind::InvalidValue));
                }
                value.set_sensitive(true);
                crate::sink::EncodedValues::single(value)
            }
            FieldLinesIter::Many(mut values) => {
                for value in &mut values {
                    if value.is_empty() {
                        return Err(InsertError::new(InsertErrorKind::InvalidValue));
                    }
                    value.set_sensitive(true);
                }
                crate::sink::EncodedValues::from_vec(values)
            }
        })
    }
}

impl FromStr for SetCookieOwned {
    type Err = DecodeError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let mut cookies = Self::new();
        cookies.push_str(value)?;
        Ok(cookies)
    }
}

impl Default for SetCookieOwned {
    fn default() -> Self {
        Self::new()
    }
}

impl<'a> SetCookieView<'a> {
    /// Iterates the borrowed field values.
    ///
    /// # Examples
    ///
    /// ```rust
    /// # #[cfg(feature = "http")]
    /// # fn main() -> Result<(), http_headers::DecodeError> {
    /// use http::HeaderMap;
    /// use http_headers::Field;
    /// use http_headers::headers::SetCookie;
    /// let mut map = HeaderMap::new();
    /// map.append(
    ///     http::header::SET_COOKIE,
    ///     http::HeaderValue::from_static("a=1"),
    /// );
    /// assert_eq!(
    ///     SetCookie::view(&map)?.map(|cookies| cookies.iter().count()),
    ///     Some(1)
    /// );
    /// # Ok::<(), http_headers::DecodeError>(())
    /// # }
    /// # #[cfg(not(feature = "http"))]
    /// # fn main() {}
    /// ```
    pub fn iter(&self) -> impl Iterator<Item = FieldValueRef<'a>> + '_ {
        self.values.repeated().map(|value| value.with_sensitive(true))
    }

    /// Returns the number of cookie field values.
    ///
    /// # Examples
    ///
    /// ```rust
    /// # #[cfg(feature = "http")]
    /// # fn main() -> Result<(), http_headers::DecodeError> {
    /// use http::HeaderMap;
    /// use http_headers::Field;
    /// use http_headers::headers::SetCookie;
    /// let mut map = HeaderMap::new();
    /// map.append(
    ///     http::header::SET_COOKIE,
    ///     http::HeaderValue::from_static("a=1"),
    /// );
    /// assert_eq!(SetCookie::view(&map)?.map(|cookies| cookies.len()), Some(1));
    /// # Ok::<(), http_headers::DecodeError>(())
    /// # }
    /// # #[cfg(not(feature = "http"))]
    /// # fn main() {}
    /// ```
    #[must_use]
    pub fn len(&self) -> usize {
        self.values.len()
    }

    /// Returns whether no cookie field values are present.
    ///
    /// # Examples
    ///
    /// ```rust
    /// # #[cfg(feature = "http")]
    /// # fn main() -> Result<(), http_headers::DecodeError> {
    /// use http::HeaderMap;
    /// use http_headers::Field;
    /// use http_headers::headers::SetCookie;
    /// let mut map = HeaderMap::new();
    /// map.append(
    ///     http::header::SET_COOKIE,
    ///     http::HeaderValue::from_static("a=1"),
    /// );
    /// assert_eq!(
    ///     SetCookie::view(&map)?.map(|cookies| cookies.is_empty()),
    ///     Some(false)
    /// );
    /// # Ok::<(), http_headers::DecodeError>(())
    /// # }
    /// # #[cfg(not(feature = "http"))]
    /// # fn main() {}
    /// ```
    #[must_use]
    #[expect(
        clippy::unused_self,
        reason = "a SetCookie view is nonempty by construction and this query keeps collection semantics"
    )]
    pub fn is_empty(&self) -> bool {
        false
    }
}

impl<'a> IntoIterator for &'a SetCookieOwned {
    type Item = &'a FieldValue;
    type IntoIter = SetCookieIter<'a>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl<'a> IntoIterator for &'a mut SetCookieOwned {
    type Item = &'a mut FieldValue;
    type IntoIter = SetCookieIterMut<'a>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter_mut()
    }
}

impl IntoIterator for SetCookieOwned {
    type Item = FieldValue;
    type IntoIter = SetCookieIntoIter;

    fn into_iter(self) -> Self::IntoIter {
        SetCookieIntoIter(match self.values {
            FieldLinesIter::Empty => SetCookieIntoIterInner::One(None),
            FieldLinesIter::One(value) => SetCookieIntoIterInner::One(Some(value)),
            FieldLinesIter::Many(values) => SetCookieIntoIterInner::Many(values.into_iter()),
        })
    }
}

impl Field for SetCookie {
    type View<'a> = SetCookieView<'a>;
    type Owned = SetCookieOwned;

    fn name() -> &'static FieldName {
        &FieldName::SetCookie
    }

    #[expect(
        clippy::inline_always,
        reason = "generic header forwarding should monomorphize into each source call site"
    )]
    #[inline(always)]
    // #[gamma::skip(parameter.default_shadow, tag = "equivalent", reason = "The unused decode mode is the only defaultable parameter; generic &S has no Default bound")]
    fn view_with<S>(source: &S, _mode: crate::DecodeMode) -> Result<Option<Self::View<'_>>, DecodeError>
    where
        S: FieldSource + ?Sized,
    {
        decode_view_values(source.lines(Self::name()))
    }

    #[expect(
        clippy::inline_always,
        reason = "generic header forwarding should monomorphize into each source call site"
    )]
    #[inline(always)]
    // #[gamma::skip(parameter.default_shadow, tag = "equivalent", reason = "The unused decode mode is the only defaultable parameter; generic &S has no Default bound")]
    fn owned_with<S>(source: &S, _mode: crate::DecodeMode) -> Result<Option<Self::Owned>, DecodeError>
    where
        S: FieldSource + ?Sized,
    {
        decode_owned_values(source.lines(Self::name()))
    }

    #[expect(
        clippy::inline_always,
        reason = "generic header forwarding should monomorphize into each sink call site"
    )]
    #[inline(always)]
    fn insert<S>(sink: &mut S, value: Self::Owned) -> Result<(), InsertError>
    where
        S: FieldSink + ?Sized,
    {
        sink.set_values(Self::name(), value.into_sensitive_encoded_values()?)
    }
}

fn decode_view_values(values: Option<FieldLines<'_>>) -> Result<Option<SetCookieView<'_>>, DecodeError> {
    let Some(values) = values else {
        return Ok(None);
    };
    values.validate_custom_source()?;
    let mut iter = values.repeated();
    if let Some(value) = iter.next() {
        validate(value)?;
    }
    iter.try_for_each(validate)?;
    Ok(Some(SetCookieView { values }))
}

fn decode_owned_values(values: Option<FieldLines<'_>>) -> Result<Option<SetCookieOwned>, DecodeError> {
    let Some(values) = values else {
        return Ok(None);
    };
    let mut decoded = SetCookieOwned {
        values: FieldLinesIter::empty(),
    };
    for (value, mut owned) in values.repeated_owned()? {
        validate(value)?;
        // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "Setting the existing sensitivity bit to true again is idempotent and changes neither bytes nor ownership")]
        if !owned.is_sensitive() {
            owned.set_sensitive(true);
        }
        decoded.values.push(owned);
    }
    Ok(Some(decoded))
}

fn validate(value: FieldValueRef<'_>) -> Result<(), DecodeError> {
    if value.as_bytes().is_empty() {
        Err(super::invalid_syntax(&FieldName::SetCookie))
    } else {
        Ok(())
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    #![expect(
        clippy::assertions_on_result_states,
        reason = "tests classify parser outcomes without needing successful values"
    )]

    use super::{SetCookie, SetCookieOwned};
    use crate::sink::{EncodedValues, FieldSink, InsertError, InsertErrorKind};
    use crate::source::{FieldLines, FieldSource};
    use crate::{DecodeErrorKind, FieldName, FieldValue, TestSink};

    struct Source(Vec<FieldValue>);

    impl FieldSource for Source {
        fn lines(&self, name: &'static FieldName) -> Option<FieldLines<'_>> {
            (name == &FieldName::SetCookie)
                .then(|| FieldLines::from_slice(name, &self.0))
                .flatten()
        }
    }

    #[test]
    fn owned_collection_covers_storage_and_iterator_forms() {
        let mut cookies = SetCookieOwned::default();
        assert!(cookies.is_empty());
        assert_eq!(cookies.len(), 0);
        cookies.push(FieldValue::from_static("a=1")).expect("nonempty cookie");
        cookies.push_str("b=2").expect("valid cookie string");
        assert_eq!(cookies.len(), 2);
        assert!(cookies.iter().all(FieldValue::is_sensitive));
        cookies.iter_mut().for_each(|value| value.set_sensitive(true));
        assert_eq!((&cookies).into_iter().count(), 2);
        assert_eq!((&mut cookies).into_iter().count(), 2);
        assert!(format!("{cookies:?}").contains("value_count"));
        assert_eq!(cookies.clone().into_iter().count(), 2);

        let parsed = "c=3".parse::<SetCookieOwned>().expect("one cookie parses");
        assert_eq!(parsed.len(), 1);
        assert_eq!(
            "".parse::<SetCookieOwned>().expect_err("empty cookie must fail").kind(),
            DecodeErrorKind::InvalidSyntax
        );
        assert!(cookies.push_str("\n").is_err());
    }

    #[test]
    fn header_decoding_and_encoding_cover_absent_empty_and_repeated() {
        let source = Source(vec![FieldValue::from_static("a=1"), FieldValue::from_static("b=2")]);
        let view = SetCookie::view(&source).expect("valid repeated cookies").expect("present");
        assert_eq!(view.len(), 2);
        assert!(!view.is_empty());
        assert_eq!(view.iter().count(), 2);
        assert!(format!("{view:?}").contains("value_count"));

        let owned = SetCookie::owned(&source).expect("valid owned cookies").expect("present");
        assert!(owned.iter().all(FieldValue::is_sensitive));

        let mut first = FieldValue::from_static("a=1");
        first.set_sensitive(true);
        let mut second = FieldValue::from_static("b=2");
        second.set_sensitive(true);
        assert!(
            SetCookie::owned(&Source(vec![first, second]))
                .expect("sensitive cookies remain valid")
                .expect("present")
                .iter()
                .all(FieldValue::is_sensitive)
        );

        let mut table = TestSink::new();
        SetCookie::insert(&mut table, owned).expect("table accepts cookies");
        assert_eq!(table.lines(&FieldName::SetCookie).expect("cookies stored").repeated().count(), 2);
        table.remove_values(&FieldName::SetCookie);
        assert!(SetCookie::view(&table).expect("absence is valid").is_none());
        assert!(SetCookie::owned(&table).expect("absence is valid").is_none());

        let invalid = Source(vec![FieldValue::from_static("a=1"), FieldValue::from_static("")]);
        assert!(SetCookie::view(&invalid).is_err());
        assert!(SetCookie::owned(&invalid).is_err());

        let empty = Source(vec![FieldValue::from_static("")]);
        assert!(SetCookie::view(&empty).is_err());
        assert!(SetCookie::owned(&empty).is_err());

        let _ = EncodedValues::new();
    }

    #[test]
    fn emission_rejects_values_invalidated_through_mutable_iteration() {
        let mut cookies = SetCookieOwned::new();
        cookies.push_str("a=1").expect("valid cookie");
        *cookies.iter_mut().next().expect("one cookie") = FieldValue::from_static("");

        let mut sink = TestSink::new();
        assert_eq!(
            SetCookie::insert(&mut sink, cookies),
            Err(InsertError::new(InsertErrorKind::InvalidValue))
        );
        assert!(sink.lines(&FieldName::SetCookie).is_none());

        let mut cookies = SetCookieOwned::new();
        cookies.push_str("a=1").expect("valid cookie");
        *(&mut cookies).into_iter().next().expect("one cookie") = FieldValue::from_static("");
        assert_eq!(
            crate::sink::FieldSinkExt::append_set_cookie(&mut sink, cookies).err(),
            Some(InsertError::new(InsertErrorKind::InvalidValue))
        );
        assert!(sink.lines(&FieldName::SetCookie).is_none());
    }

    #[test]
    fn borrowed_iterators_support_indexed_skips_and_type_derived_debug_labels() {
        let mut cookies = SetCookieOwned::new();
        for raw in ["a=1", "b=2", "c=3", "d=4"] {
            cookies.push_str(raw).unwrap();
        }

        let mut iter = cookies.iter();
        assert_eq!(format!("{iter:?}"), "SetCookieIter { remaining: 4 }");
        assert_eq!(iter.nth(1).unwrap().as_bytes(), b"b=2");
        assert_eq!(iter.nth_back(1).unwrap().as_bytes(), b"c=3");
        assert_eq!(iter.len(), 0);
        assert!(iter.nth(1).is_none());
        assert!(iter.nth_back(1).is_none());

        let mut iter_mut = cookies.iter_mut();
        assert_eq!(format!("{iter_mut:?}"), "SetCookieIterMut { remaining: 4 }");
        *iter_mut.nth(1).unwrap() = FieldValue::from_static("b=updated");
        *iter_mut.nth_back(1).unwrap() = FieldValue::from_static("c=updated");
        assert_eq!(iter_mut.len(), 0);
        assert!(iter_mut.nth(1).is_none());
        assert!(iter_mut.nth_back(1).is_none());

        let into_iter = cookies.into_iter();
        assert_eq!(format!("{into_iter:?}"), "SetCookieIntoIter { remaining: 4 }");
        assert_eq!(
            into_iter.map(|value| value.as_bytes().to_vec()).collect::<Vec<_>>(),
            [b"a=1".to_vec(), b"b=updated".to_vec(), b"c=updated".to_vec(), b"d=4".to_vec()]
        );
    }

    #[test]
    fn set_cookie_iterators_pin_auto_trait_guarantees() {
        use std::panic::{RefUnwindSafe, UnwindSafe};

        use super::{SetCookieIntoIter, SetCookieIter, SetCookieIterMut};

        fn assert_send_sync_unpin<T: Send + Sync + Unpin>() {}
        fn assert_unwind_safe<T: UnwindSafe + RefUnwindSafe>() {}
        fn assert_ref_unwind_safe<T: RefUnwindSafe>() {}

        trait NotUnwindSafe<Marker> {
            fn assert_not_unwind_safe() {}
        }
        impl<T: ?Sized> NotUnwindSafe<()> for T {}
        impl<T: ?Sized + UnwindSafe> NotUnwindSafe<u8> for T {}

        // Shared and owning iterators expose full thread- and unwind-safety guarantees.
        assert_send_sync_unpin::<SetCookieIter<'_>>();
        assert_unwind_safe::<SetCookieIter<'_>>();
        assert_send_sync_unpin::<SetCookieIntoIter>();
        assert_unwind_safe::<SetCookieIntoIter>();

        // Mutable slice iteration exposes `&mut FieldValue`, so `SetCookieIterMut` is
        // intentionally `!UnwindSafe` while remaining `Send + Sync + Unpin + RefUnwindSafe`.
        assert_send_sync_unpin::<SetCookieIterMut<'_>>();
        assert_ref_unwind_safe::<SetCookieIterMut<'_>>();
        <SetCookieIterMut<'_> as NotUnwindSafe<_>>::assert_not_unwind_safe();
    }
}
