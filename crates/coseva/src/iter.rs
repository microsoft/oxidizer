// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Iterators over records and their fields.
//!
//! Record iterators yield owned values because [`Iterator`] cannot lend an item
//! that borrows its parser. If you can read records in place or reuse one
//! buffer across the loop, use [`crate::Line`] instead.
//!
//! Each iterator has a plain form and a `matching_` form. The iterator stores
//! the filter in a field on the same type, so pushdown filtering adds no extra
//! iterator types.
//!
//! Every owned-record iterator in this module is fail-fast: after yielding its
//! first `Err`, subsequent calls to `next` return `None`.

use core::borrow::BorrowMut;
use core::marker::PhantomData;
use core::ops::ControlFlow;

#[cfg(any(test, feature = "serde"))]
use serde::de::DeserializeOwned;

#[doc(inline)]
pub use crate::byte_record::{ByteRecordIntoIter, ByteRecordIter};
use crate::encoding::{CsvDecodeOwned, DecodeNew};
use crate::engine::TypedMapping;
#[doc(inline)]
pub use crate::field_projection::{ProjectedFields, ProjectedTextFields};
use crate::line::LineSource;
#[doc(inline)]
pub use crate::record::RecordIter;
#[doc(inline)]
pub use crate::text_record::{TextRecordIntoIter, TextRecordIter};
use crate::{ByteRecord, Error, Predicate, TextRecord};
/// Shared state for every record iterator.
///
/// One cursor type holds the shared iteration logic. The four iterator types
/// define only how they process each located line.
///
/// `H` determines how the cursor holds the parser. A parser method borrows the
/// parser, while a whole-document entry point moves the parser into the
/// iterator. Because both forms implement [`BorrowMut<P>`], the record
/// iterators work with either one.
#[derive(Debug)]
struct Cursor<'parser, P: ?Sized, H> {
    /// Parser that supplies the records, either borrowed or owned.
    parser: H,
    /// Pushdown filter supplied by a `matching_` call.
    predicate: Option<&'parser Predicate>,
    /// Marks the end of the run so the cursor does not retry a reported error.
    done: bool,
    /// Mapping from target type fields to header columns.
    ///
    /// Typed runs resolve this mapping on first use and reuse it for the rest
    /// of the run.
    mapping: Option<TypedMapping>,
    /// Ties the cursor to the parser type it borrows through.
    marker: PhantomData<fn() -> *mut P>,
}

impl<'parser, P: ?Sized, H: BorrowMut<P>> Cursor<'parser, P, H> {
    /// Start a run over `parser`, optionally filtered by `predicate`.
    fn new(parser: H, predicate: Option<&'parser Predicate>) -> Self {
        Self {
            parser,
            predicate,
            done: false,
            mapping: None,
            marker: PhantomData,
        }
    }

    fn finish(&mut self) {
        self.done = true;
    }

    /// End the run and hand back the reason.
    fn end(&mut self, error: Error) -> Error {
        self.finish();
        error
    }
}

impl<P: LineSource + ?Sized, H: BorrowMut<P>> Cursor<'_, P, H> {
    /// Advance to the next record and stop at input end or on error.
    ///
    /// Returns `None` after the run ends so a caller can propagate it directly.
    /// Returns `Some(Err(_))` once for a failure.
    fn step(&mut self) -> Option<Result<(), Error>> {
        if self.done {
            // #[gamma::skip(return_value.default, reason = "Option::default() is exactly None")]
            return None;
        }
        match self.parser.borrow_mut().advance_line(self.predicate) {
            Ok(ControlFlow::Continue(())) => Some(Ok(())),
            Ok(ControlFlow::Break(())) => {
                self.finish();
                None
            }
            Err(error) => Some(Err(self.end(error))),
        }
    }
}

/// Generate an iterator over owned records of one kind.
///
/// The four iterators share the same cursor protocol. Each iterator defines
/// only the view it takes of a located line.
macro_rules! record_iterator {
    (
        $(#[$meta:meta])*
        $name:ident<$item:ty> $(where T: $bound:path)?,
        |$cursor:ident| $body:block
    ) => {
        $(#[$meta])*
        ///
        /// This iterator stops yielding (`None`) after the first error.
        ///
        /// When borrowing a parser mutably (`H = &mut P`), this iterator is not
        /// [`core::panic::UnwindSafe`] because advancing the cursor mutates
        /// reader state before item construction can panic.
        pub struct $name<'parser, P: ?Sized, T = (), H = &'parser mut P> {
            cursor: Cursor<'parser, P, H>,
            marker: PhantomData<fn() -> T>,
        }

        impl<P: ?Sized, T, H> core::fmt::Debug for $name<'_, P, T, H> {
            fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                f.debug_struct(stringify!($name))
                    .field("done", &self.cursor.done)
                    .field("filtered", &self.cursor.predicate.is_some())
                    .field("mapped", &self.cursor.mapping.is_some())
                    .finish_non_exhaustive()
            }
        }

        impl<'parser, P: ?Sized, T, H: BorrowMut<P>> $name<'parser, P, T, H> {
            /// Start a run over `parser`, optionally filtered by `predicate`.
            pub(crate) fn new(
                parser: H,
                predicate: Option<&'parser Predicate>,
            ) -> Self {
                Self {
                    cursor: Cursor::new(parser, predicate),
                    marker: PhantomData,
                }
            }
        }

        impl<P: LineSource + ?Sized, T, H: BorrowMut<P>> Iterator for $name<'_, P, T, H>
        $(where T: $bound)?
        {
            type Item = Result<$item, Error>;

            fn next(&mut self) -> Option<Self::Item> {
                let $cursor = self;
                $body
            }
        }

        impl<P: LineSource + ?Sized, T, H: BorrowMut<P>> core::iter::FusedIterator
            for $name<'_, P, T, H>
        $(where T: $bound)?
        {
        }
    };
}

record_iterator! {
    /// Iterator over owned byte records.
    ///
    /// Each item allocates a fresh record. To refill one record instead, use
    /// [`crate::Line::read_byte_record_into`].
    /// Created by [`crate::stream::adapters::SliceReader::byte_records`] and
    /// its reader counterparts.
    ByteRecords<ByteRecord>,
    |this| {
        if let Err(error) = this.cursor.step()? {
            return Some(Err(error));
        }
        let mut output = ByteRecord::new();
        match this.cursor.parser.borrow_mut().line_view().read_byte_record_into(&mut output) {
            Ok(()) => Some(Ok(output)),
            Err(error) => Some(Err(this.cursor.end(error))),
        }
    }
}

record_iterator! {
    /// Iterator over owned records of valid UTF-8.
    ///
    /// Each item allocates a fresh record. To refill one record instead, use
    /// [`crate::Line::read_text_record_into`].
    /// Created by [`crate::stream::adapters::SliceReader::text_records`] and
    /// its reader counterparts.
    TextRecords<TextRecord>,
    |this| {
        if let Err(error) = this.cursor.step()? {
            return Some(Err(error));
        }
        let mut output = TextRecord::new();
        match this.cursor.parser.borrow_mut().line_view().read_text_record_into(&mut output) {
            Ok(()) => Some(Ok(output)),
            Err(error) => Some(Err(this.cursor.end(error))),
        }
    }
}

record_iterator! {
    /// Iterator over independently owned typed records.
    ///
    /// The iterator resolves the mapping from target type fields to headers
    /// once for the whole run. Typed projection skips field conversion for
    /// omitted columns, while parsing and any required unescaping still
    /// materialize the full CSV record.
    /// For an example, see [`crate::encoding::CsvDecode`].
    DecodedRecords<T> where T: CsvDecodeOwned,
    |this| {
        if this.cursor.done {
            return None;
        }
        if this.cursor.mapping.is_none() {
            match this.cursor
                .parser
                .borrow_mut()
                .resolve_typed_mapping(T::field_names(), T::field_aliases()) {
                Ok(mapping) => this.cursor.mapping = Some(mapping),
                Err(error) => return Some(Err(this.cursor.end(error))),
            }
        }
        if let Err(error) = this.cursor.step()? {
            return Some(Err(error));
        }
        let cursor = &mut this.cursor;
        let mapping = cursor
            .mapping
            .as_ref()
            .expect("the mapping is resolved above");
        match cursor.parser.borrow_mut().decode_through(mapping, DecodeNew::<T>::new()) {
            Ok(decoded) => Some(Ok(decoded)),
            Err(error) => Some(Err(this.cursor.end(error))),
        }
    }
}

#[cfg(any(test, feature = "serde"))]
record_iterator! {
    /// Iterator over independently owned Serde-deserialized records.
    ///
    /// For an example, see [`crate::serde::deserialize_from_slice`].
    DeserializedRecords<T> where T: DeserializeOwned,
    |this| {
        if let Err(error) = this.cursor.step()? {
            return Some(Err(error));
        }
        // An owned value borrows nothing from the window, so the record view
        // built for it ends with this call.
        match this.cursor.parser.borrow_mut().line_view().deserialized::<T>() {
            Ok(value) => Some(Ok(value)),
            Err(error) => Some(Err(this.cursor.end(error))),
        }
    }
}

/// Generate the owned-record iterator methods for a parser type.
///
/// Each kind has a plain form and a `matching_` form. They differ only in the
/// predicate they pass to the scan.
macro_rules! record_iterators {
    ([$($generics:tt)*], $parser:ty) => {
        impl<$($generics)*> $parser {
            /// Iterate over owned byte records.
            ///
            /// Each item allocates a fresh record, and the iterator stops
            /// yielding after the first error. If you can reuse one record
            /// buffer across the loop, use [`Self::next_line`] with
            /// [`Line::read_byte_record_into`](crate::Line::read_byte_record_into).
            #[inline]
            pub fn byte_records(&mut self) -> ByteRecords<'_, Self> {
                ByteRecords::new(self, None)
            }

            /// Iterate over owned byte records that satisfy `predicate`.
            ///
            /// Matches are evaluated against the logical parsed field value;
            /// when raw bytes prove a record cannot match, the scan skips it
            /// without splitting it into fields. Stops yielding after the
            /// first error. See [`Predicate`].
            #[inline]
            pub fn matching_byte_records<'scan>(
                &'scan mut self,
                predicate: &'scan Predicate,
            ) -> ByteRecords<'scan, Self> {
                ByteRecords::new(self, Some(predicate))
            }

            /// Iterate over owned records of valid UTF-8.
            ///
            /// Each item allocates a fresh record, and the iterator stops
            /// yielding after the first error. If you can reuse one record
            /// buffer across the loop, use [`Self::next_line`] with
            /// [`Line::read_text_record_into`](crate::Line::read_text_record_into).
            #[inline]
            pub fn text_records(&mut self) -> TextRecords<'_, Self> {
                TextRecords::new(self, None)
            }

            /// Iterate over owned records of valid UTF-8 that satisfy
            /// `predicate`.
            ///
            /// Matches are evaluated against the logical parsed field value;
            /// when raw bytes prove a record cannot match, the scan skips it
            /// without splitting it into fields. Stops yielding after the
            /// first error. See [`Predicate`].
            #[inline]
            pub fn matching_text_records<'scan>(
                &'scan mut self,
                predicate: &'scan Predicate,
            ) -> TextRecords<'scan, Self> {
                TextRecords::new(self, Some(predicate))
            }

            /// Iterate over independently owned typed records.
            ///
            /// Typed projection skips field conversion for omitted columns,
            /// while parsing and any required unescaping still materialize the
            /// full CSV record. Stops yielding after the first error. Deriving
            /// [`CsvDecode`](crate::encoding::CsvDecode) as shown below
            /// requires the `derive` Cargo feature.
            ///
            /// ```
            /// use coseva::config::ParseOptions;
            /// use coseva::format::Csv;
            /// use coseva::stream::adapters::SliceReader;
            /// # #[cfg(feature = "derive")] {
            /// use coseva::encoding::CsvDecode;
            ///
            /// #[derive(CsvDecode)]
            /// struct City {
            ///     name: String,
            ///     population: u64,
            /// }
            ///
            /// let mut reader = SliceReader::<Csv>::new(
            ///     b"name,population\nBoston,650706\nDenver,715522\n",
            ///     ParseOptions::new(),
            /// )?;
            /// let cities: Vec<City> = reader.decoded_records().collect::<Result<_, _>>()?;
            /// assert_eq!(cities.len(), 2);
            /// assert_eq!(cities[1].name, "Denver");
            /// # }
            /// # Ok::<(), coseva::Error>(())
            /// ```
            #[inline]
            pub fn decoded_records<T>(&mut self) -> DecodedRecords<'_, Self, T>
            where
                T: CsvDecodeOwned,
            {
                DecodedRecords::new(self, None)
            }

            /// Iterate over independently owned typed records that satisfy
            /// `predicate`.
            ///
            /// Matches are evaluated against the logical parsed field value;
            /// when raw bytes prove a record cannot match, the scan skips it
            /// without splitting or decoding it. Stops yielding after the
            /// first error. See [`Predicate`].
            #[inline]
            pub fn matching_decoded_records<'scan, T>(
                &'scan mut self,
                predicate: &'scan Predicate,
            ) -> DecodedRecords<'scan, Self, T>
            where
                T: CsvDecodeOwned,
            {
                DecodedRecords::new(self, Some(predicate))
            }

            /// Iterate over independently owned Serde-deserialized records.
            ///
            /// The iterator discovers headers on the first call to `next()` and
            /// stops yielding after the first error.
            ///
            /// ```
            /// use coseva::config::ParseOptions;
            /// use coseva::format::Csv;
            /// use coseva::stream::adapters::SliceReader;
            /// use serde::Deserialize;
            ///
            /// #[derive(Deserialize)]
            /// struct City {
            ///     name: String,
            ///     population: u64,
            /// }
            ///
            /// let mut reader = SliceReader::<Csv>::new(
            ///     b"name,population\nBoston,650706\nDenver,715522\n",
            ///     ParseOptions::new(),
            /// )?;
            /// let cities: Vec<City> = reader.deserialized_records().collect::<Result<_, _>>()?;
            /// assert_eq!(cities.len(), 2);
            /// assert_eq!(cities[1].name, "Denver");
            /// # Ok::<(), coseva::Error>(())
            /// ```
            #[cfg(any(test, feature = "serde"))]
            #[inline]
            pub fn deserialized_records<T>(&mut self) -> DeserializedRecords<'_, Self, T>
            where
                T: DeserializeOwned,
            {
                DeserializedRecords::new(self, None)
            }

            /// Iterate over independently owned Serde-deserialized records that
            /// satisfy `predicate`.
            ///
            /// Matches are evaluated against the logical parsed field value;
            /// when raw bytes prove a record cannot match, the scan skips it
            /// without splitting or deserializing it. Stops yielding after the
            /// first error. See [`Predicate`].
            #[cfg(any(test, feature = "serde"))]
            #[inline]
            pub fn matching_deserialized_records<'scan, T>(
                &'scan mut self,
                predicate: &'scan Predicate,
            ) -> DeserializedRecords<'scan, Self, T>
            where
                T: DeserializeOwned,
            {
                DeserializedRecords::new(self, Some(predicate))
            }
        }
    };
}

record_iterators!(
    ['input, F: crate::format::CsvFormat],
    crate::stream::adapters::SliceReader<'input, F>
);
#[cfg(any(test, feature = "std"))]
record_iterators!(
    [R: ::std::io::Read, F: crate::format::CsvFormat],
    crate::stream::adapters::IoReader<R, F>
);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Headers, ParseOptions};
    use crate::error::ErrorKind;
    use crate::format::Csv;
    use crate::stream::adapters::SliceReader;

    #[test]
    fn ending_a_cursor_marks_it_done() {
        let mut parser = ();
        let mut cursor: Cursor<'_, (), &mut ()> = Cursor::new(&mut parser, None);
        let error = Error::detailed(ErrorKind::Decode, "failed");
        assert_eq!(cursor.end(error).kind(), ErrorKind::Decode);
        assert!(cursor.done);
    }

    #[test]
    fn reaching_input_end_marks_the_cursor_done() {
        let mut parser = SliceReader::<Csv>::new(b"", ParseOptions::new().headers(Headers::None)).expect("valid parser");
        let mut cursor: Cursor<'_, SliceReader<'_, Csv>, _> = Cursor::new(&mut parser, None);
        assert!(cursor.step().is_none());
        assert!(cursor.done);
        assert!(cursor.step().is_none());
    }

    #[test]
    fn public_record_iterators_preserve_auto_traits() {
        const fn assert_send_sync_unpin<T: Send + Sync + Unpin>() {}

        assert_send_sync_unpin::<ByteRecords<'_, SliceReader<'_>>>();
        assert_send_sync_unpin::<TextRecords<'_, SliceReader<'_>>>();
        assert_send_sync_unpin::<DecodedRecords<'_, SliceReader<'_>, std::rc::Rc<()>>>();
        assert_send_sync_unpin::<DecodedRecords<'_, SliceReader<'_>, std::rc::Rc<()>, SliceReader<'_>>>();
        #[cfg(any(test, feature = "serde"))]
        assert_send_sync_unpin::<DeserializedRecords<'_, SliceReader<'_>, std::rc::Rc<()>>>();
    }
}
