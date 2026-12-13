// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use core::mem;
use core::str::Utf8Error;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering::Relaxed;

use coseva_unsafe::storage::Utf8RecordStorage;

use crate::ByteRecord;

/// Per-parser cache of validated header names for Serde.
#[derive(Debug)]
pub(crate) struct StructCache {
    /// Header names validated as UTF-8, in CSV column order. Truncated at
    /// `invalid` when a header is not valid UTF-8.
    names: Utf8RecordStorage,
    /// The first column whose header is not valid UTF-8, with its error.
    invalid: Option<(usize, Utf8Error)>,
    /// Total header column count, including any invalid tail.
    columns: usize,
    /// Zero until searched, one for distinct names, or the duplicate column plus two.
    ///
    /// `Relaxed` ordering suffices because `names` is immutable whenever
    /// `first_repeated_column` runs (only `&mut self` methods mutate it), and
    /// `find_first_repeated_column` is a pure deterministic function of `names`
    /// that publishes no other memory. Concurrent callers may compute the same
    /// state independently and store the identical value.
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

    /// Total header column count, including any invalid UTF-8 tail.
    pub(super) const fn column_count(&self) -> usize {
        self.columns
    }

    /// Validated header name at `column`, if `column` lies within the valid
    /// UTF-8 prefix.
    pub(super) fn name(&self, column: usize) -> Option<&str> {
        self.names.get(column)
    }

    /// Resolves the header name at `column`, returning the cached UTF-8 error
    /// when `column` falls at or past an invalid UTF-8 header.
    ///
    /// Returns `Ok(None)` once `column` reaches the end of the header record.
    pub(super) fn column_name(&self, column: usize) -> Result<Option<&str>, (usize, Utf8Error)> {
        if let Some(name) = self.names.get(column) {
            return Ok(Some(name));
        }
        if let Some((invalid_col, error)) = self.invalid
            && column < self.columns
        {
            return Err((invalid_col, error));
        }
        Ok(None)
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
        const STACK_LIMIT: usize = 64;

        let count = self.names.len();
        if count < 2 {
            return None;
        }
        if count <= STACK_LIMIT {
            let mut stack = [("", 0usize); STACK_LIMIT];
            for (slot, pair) in stack[..count].iter_mut().zip(self.names.iter().zip(0..)) {
                *slot = pair;
            }
            first_repeated_in_slice(&mut stack[..count])
        } else {
            let mut heap: Vec<(&str, usize)> = self.names.iter().zip(0..).collect();
            first_repeated_in_slice(&mut heap)
        }
    }
}

fn first_repeated_in_slice(names: &mut [(&str, usize)]) -> Option<usize> {
    names.sort_unstable();
    names.windows(2).filter(|pair| pair[0].0 == pair[1].0).map(|pair| pair[1].1).min()
}

#[cfg(test)]
mod tests {
    use std::sync::Barrier;
    use std::thread;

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
            cache.reset();
            assert_eq!(cache.first_repeated_column(), None);
        }

        // Resyncing directly without an explicit reset must replace the cached result.
        let duplicate: ByteRecord = ["x", "a", "x"].into_iter().collect();
        let distinct: ByteRecord = ["x", "a", "b"].into_iter().collect();
        cache.sync(Some(&duplicate));
        assert_eq!(cache.first_repeated_column(), Some(2));
        cache.sync(Some(&distinct));
        assert_eq!(cache.first_repeated_column(), None);
    }

    #[test]
    fn concurrent_first_repeated_column_reads_return_the_same_duplicate() {
        let headers: ByteRecord = ["x", "a", "x", "a", "b"].into_iter().collect();
        let mut cache = StructCache::new();
        cache.sync(Some(&headers));

        let shared = &cache;
        let thread_count = 4;
        let barrier = Barrier::new(thread_count);

        thread::scope(|scope| {
            let mut handles = Vec::with_capacity(thread_count);
            for _ in 0..thread_count {
                let barrier = &barrier;
                handles.push(scope.spawn(move || {
                    barrier.wait();
                    shared.first_repeated_column()
                }));
            }
            for handle in handles {
                assert_eq!(handle.join().unwrap(), Some(2));
            }
        });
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
        assert_eq!(cache.column_count(), 0);
        assert_eq!(cache.column_name(0).unwrap(), None);
    }

    #[test]
    fn invalid_headers_stop_at_the_first_invalid_column() {
        let headers: ByteRecord = [b"valid".as_slice(), b"\xff", b"must-not-be-cached"].into_iter().collect();
        let mut cache = StructCache::new();
        cache.sync(Some(&headers));

        assert_eq!(cache.column_count(), 3);
        assert_eq!(cache.name(0), Some("valid"));
        assert_eq!(cache.name(1), None);
        assert_eq!(cache.column_name(0).unwrap(), Some("valid"));
        let _ = cache.column_name(1).unwrap_err();
        let _ = cache.column_name(2).unwrap_err();
        assert_eq!(cache.column_name(3).unwrap(), None);
    }

    #[test]
    fn reset_clears_cached_names_errors_and_duplicate_columns() {
        let headers: ByteRecord = [b"a".as_slice(), b"a", b"\xff"].into_iter().collect();
        let mut cache = StructCache::new();
        cache.sync(Some(&headers));
        assert_eq!(cache.first_repeated_column(), Some(1));
        let _ = cache.column_name(2).unwrap_err();

        cache.reset();

        assert_eq!(cache.column_count(), 0);
        assert_eq!(cache.name(0), None);
        assert_eq!(cache.column_name(0).unwrap(), None);
        assert_eq!(cache.first_repeated_column(), None);
    }

    #[test]
    fn repeated_header_scan_handles_stack_boundary_and_heap_fallback() {
        let mut cache = StructCache::new();

        // Single-column header hits the `< 2` fast exit.
        let single: ByteRecord = core::iter::once("only").collect();
        cache.sync(Some(&single));
        assert_eq!(cache.first_repeated_column(), None);

        // Exactly 64 columns (stack threshold): distinct and repeated.
        let unique_64: Vec<String> = (0..64).map(|i| format!("c{i}")).collect();
        let headers_64: ByteRecord = unique_64.iter().map(String::as_str).collect();
        cache.sync(Some(&headers_64));
        assert_eq!(cache.first_repeated_column(), None);

        let mut dup_64 = unique_64;
        dup_64[63] = "c10".to_owned();
        dup_64[40] = "c5".to_owned();
        let headers_dup_64: ByteRecord = dup_64.iter().map(String::as_str).collect();
        cache.sync(Some(&headers_dup_64));
        assert_eq!(cache.first_repeated_column(), Some(40));

        // More than 64 columns (heap fallback): distinct and repeated.
        let unique_70: Vec<String> = (0..70).map(|i| format!("c{i}")).collect();
        let headers_70: ByteRecord = unique_70.iter().map(String::as_str).collect();
        cache.sync(Some(&headers_70));
        assert_eq!(cache.first_repeated_column(), None);

        let mut dup_70 = unique_70;
        dup_70[69] = "c1".to_owned();
        dup_70[65] = "c0".to_owned();
        let headers_dup_70: ByteRecord = dup_70.iter().map(String::as_str).collect();
        cache.sync(Some(&headers_dup_70));
        assert_eq!(cache.first_repeated_column(), Some(65));
    }
}
