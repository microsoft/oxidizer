// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use crate::Error;
use crate::encoding::EncodeVisitor;

/// Write your own type out as one CSV record.
///
/// Derive it with `#[derive(CsvEncode)]` (feature `derive`). Fields become
/// columns in declaration order. [`field_names`](CsvEncode::field_names)
/// supplies the header row, so headers never drift out of sync with the values
/// written under them. See the [module docs](super) for the `#[csv(...)]`
/// attributes that control the mapping.
///
/// ```
/// # #[cfg(feature = "derive")] {
/// use bytesbuf::mem::GlobalPool;
/// use coseva::config::EmitOptions;
/// use coseva::encoding::CsvEncode;
/// use coseva::format::Csv;
/// use coseva::stream::adapters::BytesWriter;
///
/// #[derive(CsvEncode)]
/// struct City {
///     name: &'static str,
///     population: u64,
/// }
///
/// let memory = GlobalPool::new();
/// let mut writer = BytesWriter::<Csv>::new(EmitOptions::new(), &memory)?;
/// writer.push_header::<City>()?;
/// writer.push_encoded_many([
///     City {
///         name: "Boston",
///         population: 650_706,
///     },
///     City {
///         name: "Denver",
///         population: 715_522,
///     },
/// ])?;
///
/// assert_eq!(
///     writer.finish_vec()?,
///     b"name,population\nBoston,650706\nDenver,715522\n",
/// );
/// # }
/// # Ok::<(), coseva::Error>(())
/// ```
pub trait CsvEncode {
    /// Encode `self` by calling the visitor once per output field.
    ///
    /// # Errors
    ///
    /// Returns errors from [`EncodeField`](super::EncodeField) implementations
    /// or the visitor.
    fn csv_encode<V: EncodeVisitor + ?Sized>(&self, visitor: &mut V) -> Result<(), Error>;

    /// Static CSV field names in the same order as the encoded fields.
    fn field_names() -> &'static [&'static str];
}
