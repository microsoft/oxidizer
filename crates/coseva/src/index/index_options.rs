// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use crate::config::{FormatOptions, Limits};
#[cfg(doc)]
use crate::index::{CsvIndex, CsvIndexReader};

/// Configuration that builds a [`CsvIndex`] or inspects a loaded index.
///
/// The index stores this configuration and reuses it whenever it creates a
/// parser. A record reached by seeking always uses the same format that found
/// it. Loading caps the stored limits at [`Limits::DEFAULT`], or at the limits
/// passed to [`CsvIndex::load_with_options`] or
/// [`CsvIndexReader::with_options`]. Those loaders also require the stored
/// format to match the passed format.
///
/// ```
/// use coseva::config::{FormatOptions, Limits};
/// use coseva::index::{CsvIndex, IndexOptions};
///
/// let options = IndexOptions::new()
///     .format(FormatOptions::TSV)
///     .limits(Limits::DEFAULT);
/// let index = CsvIndex::build(b"a\tb\nc\td\n", options)?;
///
/// assert_eq!(index.len(), 2);
/// # Ok::<(), coseva::Error>(())
/// ```
#[cfg_attr(any(test, feature = "serde"), derive(::serde::Serialize, ::serde::Deserialize))]
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
#[non_exhaustive]
pub struct IndexOptions {
    /// CSV format that finds record boundaries.
    ///
    /// This format must match the document, or the index will find record
    /// boundaries in the wrong places.
    pub format: FormatOptions,
    /// Parsing limits enforced while indexing, or the cap on stored limits
    /// when loading.
    pub limits: Limits,
}

impl IndexOptions {
    /// Use the default CSV format and bounded parsing limits.
    #[must_use]
    #[inline]
    pub const fn new() -> Self {
        Self {
            format: FormatOptions::CSV,
            limits: Limits::DEFAULT,
        }
    }

    /// Set the format used to locate records.
    #[must_use]
    #[inline]
    pub const fn format(mut self, format: FormatOptions) -> Self {
        self.format = format;
        self
    }

    /// Set parsing limits, or their upper bounds when loading an index.
    #[must_use]
    #[inline]
    pub const fn limits(mut self, limits: Limits) -> Self {
        self.limits = limits;
        self
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use core::panic::{RefUnwindSafe, UnwindSafe};

    use super::IndexOptions;

    #[test]
    fn index_options_is_unwind_safe() {
        const fn assert_unwind_safe<T: UnwindSafe + RefUnwindSafe>() {}
        assert_unwind_safe::<IndexOptions>();
    }
}
