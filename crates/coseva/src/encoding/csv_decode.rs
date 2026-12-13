// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use core::marker::PhantomData;

use crate::encoding::{DecodeRecord, FusedFields};
use crate::{Error, Record};

static NO_FIELD_ALIASES_STORAGE: [&[&str]; 1] = [&[]];

/// Read one CSV record into your own type.
///
/// Derive it with `#[derive(CsvDecode)]` (feature `derive`). Reader methods
/// with headers available ([`Line::decoded`], [`Line::decode_into`],
/// [`decoded_records`], and [`crate::decode_from_slice`]) match columns by
/// field name and alias; headerless readers and direct raw-record decoding
/// ([`Record::decode`], [`ByteRecord::decode`], and [`CsvDecode::csv_decode`])
/// decode positionally in declaration order. See the [module docs](super) for
/// the `#[csv(...)]` attributes that control that mapping.
///
/// The `'record` lifetime lets a decoded type borrow fields straight from the
/// backing record instead of copying them. This is the cheapest way to decode.
/// A borrowing type cannot outlive the backing record, so it works with
/// [`Line::decoded`], [`ByteRecord::decode`], and [`Record::decode`]. If a
/// decoded value must outlive the record, use [`CsvDecodeOwned`] as the bound
/// and an owning type such as `String`. The [`decoded_records`] iterator
/// requires this.
///
/// ```
/// use coseva::config::ParseOptions;
/// # #[cfg(feature = "derive")] {
/// use coseva::encoding::CsvDecode;
/// use coseva::format::Csv;
/// use coseva::stream::adapters::SliceReader;
///
/// // Borrowing: `name` points into the input, nothing is copied.
/// #[derive(CsvDecode)]
/// struct CityRef<'row> {
///     name: &'row str,
///     population: u64,
/// }
///
/// // Owning: can be collected, sent across threads, or kept.
/// #[derive(CsvDecode)]
/// struct City {
///     name: String,
///     population: u64,
/// }
///
/// let input = b"name,population\nBoston,650706\n";
///
/// let mut reader = SliceReader::<Csv>::new(input, ParseOptions::new())?;
/// let mut line = reader
///     .next_line()?
///     .ok_or_else(|| std::io::Error::other("expected one record"))?;
/// let borrowed: CityRef<'_> = line.decoded()?;
/// assert_eq!(borrowed.name, "Boston");
///
/// let mut reader = SliceReader::<Csv>::new(input, ParseOptions::new())?;
/// let owned: Vec<City> = reader.decoded_records::<City>().collect::<Result<_, _>>()?;
/// assert_eq!(owned[0].population, 650_706);
/// # }
/// # Ok::<(), Box<dyn core::error::Error>>(())
/// ```
///
/// [`ByteRecord::decode`]: crate::ByteRecord::decode
/// [`Line::decode_into`]: crate::Line::decode_into
/// [`Line::decoded`]: crate::Line::decoded
/// [`Record::decode`]: crate::Record::decode
/// [`decoded_records`]: crate::stream::adapters::SliceReader::decoded_records
pub trait CsvDecode<'record>: Sized {
    /// Decode `self` from the next record.
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] when a field is missing, is not valid UTF-8,
    /// or cannot be converted to the target type.
    fn csv_decode<R>(record: &R) -> Result<Self, Error>
    where
        R: DecodeRecord<'record> + ?Sized;

    /// Decode the next record into an existing value and reuse its allocations.
    ///
    /// The default implementation equals `*self = Self::csv_decode(record)?`,
    /// so hand-written implementations do not need to override it.
    /// `#[derive(CsvDecode)]` generates a field-wise override that decodes each
    /// field in place. Heap-bearing field types such as
    /// [`String`](alloc::string::String) and [`Vec<u8>`](alloc::vec::Vec) then
    /// reuse their buffers instead of allocating a fresh one per record.
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] under the same conditions as
    /// [`Self::csv_decode`]. On failure, `self` stays in an unspecified but
    /// valid state. The field-wise override decodes in declaration order and
    /// does not roll back fields updated before the error.
    fn csv_decode_into<R>(&mut self, record: &R) -> Result<(), Error>
    where
        R: DecodeRecord<'record> + ?Sized,
    {
        *self = Self::csv_decode(record)?;
        Ok(())
    }

    /// Static CSV field names in the same order as the decoded fields.
    ///
    /// The parser layer uses these names to resolve a header record to a
    /// positional permutation before the first data record.
    fn field_names() -> &'static [&'static str];

    /// Alternate header spellings accepted for each field, parallel to
    /// [`field_names`](Self::field_names).
    ///
    /// An empty slice means no field has alternates, which is the common case
    /// and lets header resolution skip alias matching entirely. Otherwise the
    /// outer slice has one entry per field, and each entry holds the alternates
    /// for that field.
    #[must_use]
    fn field_aliases() -> &'static [&'static [&'static str]] {
        &NO_FIELD_ALIASES_STORAGE[..0]
    }

    /// Number of CSV fields [`Self::fused_decode`] consumes, when this type
    /// supports fused decoding.
    ///
    /// The default value `None` opts out, and the parser always takes the
    /// general path. `#[derive(CsvDecode)]` sets this constant to the count of
    /// non-skipped fields.
    ///
    /// Hidden because this is an implementation detail shared between the
    /// derive macro and the parser. [`FusedFields`] cannot be constructed
    /// outside this crate, so a hand-written implementation cannot use it.
    /// Leaving the default is always correct.
    #[doc(hidden)]
    const FUSED_ARITY: Option<usize> = None;

    /// Decode from a record whose columns are already in declaration order.
    ///
    /// The parser calls this instead of [`Self::csv_decode`] after it
    /// determines that no header permutation is needed. It skips per-record
    /// mapping resolution entirely. Derived implementations expand to
    /// straight-line per-field conversions with the field count fixed at
    /// compile time.
    ///
    /// The default implementation forwards to [`Self::csv_decode`], so
    /// hand-written implementations need not override it and behave
    /// identically either way.
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] under the same conditions as
    /// [`Self::csv_decode`].
    #[doc(hidden)]
    fn fused_decode(fields: &FusedFields<'record>) -> Result<Self, Error> {
        Self::csv_decode(fields)
    }

    /// Fused counterpart to [`Self::csv_decode_into`].
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] under the same conditions as
    /// [`Self::csv_decode_into`].
    #[doc(hidden)]
    fn fused_decode_into(&mut self, fields: &FusedFields<'record>) -> Result<(), Error> {
        self.csv_decode_into(fields)
    }
}

/// A [`CsvDecode`] type that does not borrow from the record it came from.
///
/// Use this bound when a decoded value must outlive the record. For example,
/// use it to collect values into a `Vec`, send them elsewhere, or keep them
/// across further reads. [`decoded_records`](crate::stream::adapters::SliceReader::decoded_records)
/// requires this bound.
///
/// Every matching type implements this automatically. Any `T` that satisfies
/// `for<'record> CsvDecode<'record>` qualifies. A derived type whose fields all
/// own their data (`String` instead of `&str`) needs no extra work. This trait
/// exists only to spare you from writing the higher-ranked bound. For a worked
/// example, see [`CsvDecode`].
pub trait CsvDecodeOwned: for<'record> CsvDecode<'record> {}

impl<T: for<'record> CsvDecode<'record>> CsvDecodeOwned for T {}

/// Where a decoded record is deposited.
///
/// This lets the parsers share one record-production path between
/// `decoded`, which yields a fresh value, and `decode_into`, which
/// overwrites a caller-owned value in place.
pub(crate) trait DecodeSink<'record>: Sized {
    /// What the parser returns after it absorbs the record.
    type Output;
    const CAN_FUSE: bool;
    const ABSORB_IDENTITY: fn(Self, &Record<'record>) -> Result<Self::Output, Error> = if Self::CAN_FUSE {
        |sink, record| sink.absorb_fused(&FusedFields::new(record.spans, record.is_null_aware()))
    } else {
        Self::absorb::<Record<'record>>
    };

    fn absorb_fused(self, fields: &FusedFields<'record>) -> Result<Self::Output, Error>;

    /// Decode `record` into this sink.
    fn absorb<R>(self, record: &R) -> Result<Self::Output, Error>
    where
        R: DecodeRecord<'record> + ?Sized;
}

/// A sink that constructs a fresh `T` per record.
pub(crate) struct DecodeNew<T>(PhantomData<fn() -> T>);

impl<T> DecodeNew<T> {
    pub(crate) const fn new() -> Self {
        Self(PhantomData)
    }
}

impl<'record, T> DecodeSink<'record> for DecodeNew<T>
where
    T: CsvDecode<'record>,
{
    type Output = T;
    const CAN_FUSE: bool = T::FUSED_ARITY.is_some();

    #[inline]
    fn absorb_fused(self, fields: &FusedFields<'record>) -> Result<T, Error> {
        T::fused_decode(fields)
    }

    #[inline]
    fn absorb<R>(self, record: &R) -> Result<T, Error>
    where
        R: DecodeRecord<'record> + ?Sized,
    {
        T::csv_decode(record)
    }
}

/// A sink that overwrites an existing `T` in place.
impl<'record, T> DecodeSink<'record> for &mut T
where
    T: CsvDecode<'record>,
{
    type Output = ();
    const CAN_FUSE: bool = T::FUSED_ARITY.is_some();

    #[inline]
    fn absorb_fused(self, fields: &FusedFields<'record>) -> Result<(), Error> {
        self.fused_decode_into(fields)
    }

    #[inline]
    fn absorb<R>(self, record: &R) -> Result<(), Error>
    where
        R: DecodeRecord<'record> + ?Sized,
    {
        self.csv_decode_into(record)
    }
}

#[cfg(test)]
mod tests {
    use super::CsvDecode;
    use crate::Error;
    use crate::encoding::{DecodeRecord, FusedFields};
    use crate::span::{Source, Span, SpanSet};

    /// A hand-written implementation, which leaves `FUSED_ARITY` at `None`
    /// and so never overrides the fused forwarders.
    #[derive(Debug, Default, PartialEq)]
    struct Handwritten {
        city: String,
    }

    impl<'record> CsvDecode<'record> for Handwritten {
        fn csv_decode<R>(record: &R) -> Result<Self, Error>
        where
            R: DecodeRecord<'record> + ?Sized,
        {
            let city = record.get_field(0).unwrap_or_default();
            Ok(Self {
                city: String::from_utf8_lossy(city).into_owned(),
            })
        }

        fn field_names() -> &'static [&'static str] {
            &["city"]
        }
    }

    /// The parser only builds a `FusedFields` for types that opt into fusion,
    /// so the defaults are exercised here rather than through a parse.
    #[test]
    fn the_default_fused_forwarders_match_the_general_path() {
        let spans = SpanSet::from([Span::new(Source::Input, 0..6, false).expect("in range")]);
        let fields = FusedFields::new(spans.resolved(b"Boston", b""), false);

        let decoded = Handwritten::fused_decode(&fields).expect("decodes");
        assert_eq!(decoded.city, "Boston");

        let mut reused = Handwritten::default();
        reused.fused_decode_into(&fields).expect("decodes");
        assert_eq!(reused, decoded);
    }

    #[test]
    fn the_default_alias_table_is_empty() {
        let aliases = Handwritten::field_aliases();
        assert_eq!(aliases, [] as [&[&str]; 0]);
    }
}
