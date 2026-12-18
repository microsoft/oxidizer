// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use core::mem;
use core::str::Utf8Error;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering::Relaxed;

use coseva_unsafe::storage::Utf8RecordStorage;

use crate::byte_record::ByteRecord;

/// Per-parser cache of validated header names for Serde.
#[derive(Debug)]
pub(crate) struct StructCache {
    /// Header names validated as UTF-8, in CSV column order. Truncated at
    /// `invalid` when a header is not valid UTF-8.
    pub(super) names: Utf8RecordStorage,
    /// The first column whose header is not valid UTF-8, with its error.
    pub(super) invalid: Option<(usize, Utf8Error)>,
    /// Total header column count, including any invalid tail.
    pub(super) columns: usize,
    /// Zero until searched, one for distinct names, or the duplicate column plus two.
    repeated: AtomicUsize,
}

impl StructCache {
    pub(crate) fn new() -> Self {
        Self {
            names: Utf8RecordStorage::new(),
            invalid: None,
            columns: 0,
            repeated: AtomicUsize::new(0),
        }
    }

    /// Rebuild the validated header names when the header record changes.
    pub(crate) fn sync(&mut self, headers: Option<&ByteRecord>) {
        let Some(headers) = headers else {
            self.reset();
            return;
        };

        let storage = headers.storage();
        if self.invalid.is_none() && self.names.fields_eq(storage) {
            return;
        }

        self.reset();
        self.columns = storage.len();
        self.invalid = self.names.copy_valid_prefix(storage);
    }

    pub(crate) fn reset(&mut self) {
        self.names.clear();
        self.invalid.take();
        let _ = mem::take(&mut self.columns);
        self.repeated.store(0, Relaxed);
    }

    /// The first column whose header name an earlier column already carries.
    ///
    /// Only names valid as UTF-8 are compared, since a record never yields a
    /// key past the first invalid one.
    pub(super) fn first_repeated_column(&self) -> Option<usize> {
        let state = match self.repeated.load(Relaxed) {
            0 => {
                let state = self.find_first_repeated_column().map_or(1, |column| column + 2);
                self.repeated.store(state, Relaxed);
                state
            }
            state => state,
        };
        state.checked_sub(2)
    }

    #[cold]
    fn find_first_repeated_column(&self) -> Option<usize> {
        let mut names: Vec<(&str, usize)> = self.names.iter().zip(0..).collect();
        names.sort_unstable();
        names.windows(2).filter(|pair| pair[0].0 == pair[1].0).map(|pair| pair[1].1).min()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_header_cache_preserves_the_earliest_duplicate_and_resets() {
        let mut cache = StructCache::new();
        assert_eq!(cache.first_repeated_column(), None);
        for (names, repeated) in [
            (vec!["x", "a", "x", "a", "a"], Some(2)),
            (vec!["z", "z", "a", "b", "a"], Some(1)),
            (vec!["x", "y"], None),
        ] {
            let headers: ByteRecord = names.into_iter().collect();
            cache.sync(Some(&headers));
            assert_eq!(cache.first_repeated_column(), repeated);
            assert_eq!(cache.first_repeated_column(), repeated);
            assert_ne!(cache.repeated.load(Relaxed), 0);
            cache.reset();
            assert_eq!(cache.repeated.load(Relaxed), 0);
            assert_eq!(cache.first_repeated_column(), None);
        }
    }

    #[test]
    fn syncing_identical_headers_preserves_names_and_changes_replace_them() {
        let headers: ByteRecord = ["a", "b"].into_iter().collect();
        let mut cache = StructCache::new();
        cache.sync(Some(&headers));
        cache.sync(Some(&headers));
        assert_eq!(cache.names.iter().collect::<Vec<_>>(), vec!["a", "b"]);

        let one_changed: ByteRecord = ["a", "c"].into_iter().collect();
        cache.sync(Some(&one_changed));
        assert_eq!(cache.names.iter().collect::<Vec<_>>(), vec!["a", "c"]);

        let all_changed: ByteRecord = ["x", "y"].into_iter().collect();
        cache.sync(Some(&all_changed));
        assert_eq!(cache.names.iter().collect::<Vec<_>>(), vec!["x", "y"]);

        cache.sync(None);
        assert_eq!(cache.columns, 0);
        assert!(cache.names.is_empty());
    }

    #[test]
    fn invalid_headers_stop_at_the_first_invalid_column() {
        let headers: ByteRecord = [b"valid".as_slice(), b"\xff", b"must-not-be-cached"].into_iter().collect();
        let mut cache = StructCache::new();
        cache.sync(Some(&headers));

        assert_eq!(cache.columns, 3);
        assert_eq!(cache.names.iter().collect::<Vec<_>>(), vec!["valid"]);
        assert_eq!(cache.invalid.map(|(column, _)| column), Some(1));
    }

    #[test]
    fn reset_clears_cached_names_errors_and_duplicate_columns() {
        let headers: ByteRecord = [b"a".as_slice(), b"a", b"\xff"].into_iter().collect();
        let mut cache = StructCache::new();
        cache.sync(Some(&headers));
        assert_eq!(cache.first_repeated_column(), Some(1));
        assert!(cache.invalid.is_some());

        cache.reset();

        assert!(cache.names.is_empty());
        assert!(cache.invalid.is_none());
        assert_eq!(cache.columns, 0);
        assert_eq!(cache.repeated.load(Relaxed), 0);
    }
}
