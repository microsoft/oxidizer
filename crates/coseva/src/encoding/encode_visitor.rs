// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#[cfg(all(not(any(test, feature = "std")), not(test)))]
use alloc::vec::Vec;

use crate::Error;

/// Callback interface for receiving encoded CSV fields.
///
/// [`CsvEncode::csv_encode`](super::CsvEncode::csv_encode) drives the visitor
/// once for each output field in declaration order through the matching
/// callback: [`visit_field`](EncodeVisitor::visit_field),
/// [`visit_null`](EncodeVisitor::visit_null), or a scalar hook such as
/// [`visit_i64`](EncodeVisitor::visit_i64),
/// [`visit_u64`](EncodeVisitor::visit_u64), or
/// [`visit_f64`](EncodeVisitor::visit_f64). The default null and scalar hooks
/// forward to [`visit_field`](EncodeVisitor::visit_field). Implementations can
/// write to a CSV destination, collect fields in memory, or inspect the encoded
/// bytes without copying them. For a worked example, see [`CollectVisitor`].
pub trait EncodeVisitor {
    /// Receive one encoded field.
    ///
    /// `index` is the zero-based location of this field in the encoded record.
    /// `name` is the static CSV field name. `bytes` are the raw encoded bytes
    /// for this field, without any quoting or escaping.
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] when the field cannot be accepted, for
    /// example because the underlying I/O sink failed or a custom policy
    /// rejected the value via [`Error::encode_field`].
    fn visit_field(&mut self, index: usize, name: &'static str, bytes: &[u8]) -> Result<(), Error>;

    /// Receive an explicit NULL field.
    ///
    /// `index` and `name` identify the field exactly as in [`Self::visit_field`].
    ///
    /// The default implementation forwards to [`Self::visit_field`] with an
    /// empty byte slice. Visitors that do not distinguish NULL from empty (for
    /// example plain in-memory collectors) keep their existing behavior
    /// unchanged. Visitors that represent NULL distinctly (for example a
    /// [`crate::ByteRecord`]-backed collector for a database export) must
    /// override this method instead.
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] under the same conditions as
    /// [`Self::visit_field`].
    fn visit_null(&mut self, index: usize, name: &'static str) -> Result<(), Error> {
        self.visit_field(index, name, b"")
    }

    /// Receive a field this crate rendered from a number or a `bool`.
    ///
    /// `index` and `name` identify the field exactly as in [`Self::visit_field`].
    ///
    /// The default implementation forwards the rendered bytes to
    /// [`Self::visit_field`]. Emitters in this crate override it so they can
    /// frame such a field without scanning it for bytes that need quoting.
    ///
    /// Hidden because [`RenderedScalar`] cannot be constructed outside this
    /// crate, so there is nothing a hand-written implementation can usefully do
    /// with it. Leaving the default is always correct.
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] under the same conditions as
    /// [`Self::visit_field`].
    #[doc(hidden)]
    fn visit_scalar(&mut self, index: usize, name: &'static str, scalar: RenderedScalar<'_>) -> Result<(), Error> {
        self.visit_field(index, name, scalar.as_bytes())
    }
}

/// The text of a number or a `bool`, as this crate renders it.
///
/// The bytes are what `itoa` writes for an integer, what `ryu` writes for a
/// float (including `NaN`, `inf` and `-inf`), or `true` or `false`. Each byte
/// is therefore an ASCII letter, an ASCII digit, `-` or `.`.
///
/// Hidden from the docs: its constructors are crate-private, so this type exists
/// in the public signature of a hidden trait method and nowhere else. Visitors
/// receive the same bytes through [`EncodeVisitor::visit_field`] by default.
#[doc(hidden)]
#[derive(Clone, Copy, Debug)]
pub struct RenderedScalar<'a> {
    bytes: &'a [u8],
    number: bool,
}

impl<'a> RenderedScalar<'a> {
    /// Format an integer with `itoa` into caller-owned stack storage.
    #[inline]
    pub(crate) fn integer<I: itoa::Integer>(buffer: &'a mut itoa::Buffer, value: I) -> Self {
        Self {
            bytes: buffer.format(value).as_bytes(),
            number: true,
        }
    }

    /// Format a floating-point value with `ryu` into caller-owned stack storage.
    #[inline]
    pub(crate) fn float<F: ryu::Float>(buffer: &'a mut ryu::Buffer, value: F) -> Self {
        Self {
            bytes: buffer.format(value).as_bytes(),
            number: true,
        }
    }

    /// The rendered bytes, without any quoting or escaping.
    #[must_use]
    #[inline]
    pub const fn as_bytes(&self) -> &'a [u8] {
        self.bytes
    }

    /// Whether the text is a number rather than a `bool`.
    pub(crate) const fn is_number(&self) -> bool {
        self.number
    }
}

impl RenderedScalar<'static> {
    /// The text of `value`.
    pub(crate) const fn boolean(value: bool) -> Self {
        Self {
            bytes: if value { b"true" } else { b"false" },
            number: false,
        }
    }
}

/// An [`EncodeVisitor`] that collects encoded fields into a [`Vec`].
///
/// Suitable for testing and any use case where you need to materialize
/// the encoded fields of a [`CsvEncode`](super::CsvEncode) record without involving an emitter.
///
/// ```
/// # use coseva::encoding::{CollectVisitor, CsvEncode};
/// # struct MyRecord { val: u8 }
/// # impl CsvEncode for MyRecord {
/// #     fn csv_encode<V: coseva::encoding::EncodeVisitor + ?Sized>(&self, v: &mut V) -> Result<(), coseva::Error> {
/// #         v.visit_field(0, "val", &[self.val])
/// #     }
/// #     fn field_names() -> &'static [&'static str] { &["val"] }
/// # }
/// let record = MyRecord { val: 42 };
/// let mut visitor = CollectVisitor::new();
/// record.csv_encode(&mut visitor)?;
/// assert_eq!(visitor.fields(), &[vec![42u8]]);
/// # Ok::<(), coseva::Error>(())
/// ```
#[derive(Clone, Default, Eq, Hash, PartialEq)]
pub struct CollectVisitor {
    fields: Vec<Vec<u8>>,
}

impl core::fmt::Debug for CollectVisitor {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("CollectVisitor")
            .field("len", &self.fields.len())
            .finish_non_exhaustive()
    }
}

impl AsRef<[Vec<u8>]> for CollectVisitor {
    fn as_ref(&self) -> &[Vec<u8>] {
        self.fields()
    }
}

impl From<CollectVisitor> for Vec<Vec<u8>> {
    fn from(visitor: CollectVisitor) -> Self {
        visitor.into_fields()
    }
}

impl CollectVisitor {
    /// Construct a new empty visitor.
    #[must_use]
    pub const fn new() -> Self {
        Self { fields: Vec::new() }
    }

    /// Return a slice of the collected fields.
    #[must_use]
    pub fn fields(&self) -> &[Vec<u8>] {
        &self.fields
    }

    /// Consume the visitor and return the collected fields.
    #[must_use]
    pub fn into_fields(self) -> Vec<Vec<u8>> {
        self.fields
    }

    /// Number of fields collected so far.
    #[must_use]
    pub fn len(&self) -> usize {
        self.fields.len()
    }

    /// Whether the visitor holds no fields yet.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.fields.is_empty()
    }
}

impl EncodeVisitor for CollectVisitor {
    fn visit_field(&mut self, _index: usize, _name: &'static str, bytes: &[u8]) -> Result<(), Error> {
        self.fields.push(bytes.to_vec());
        Ok(())
    }
}
