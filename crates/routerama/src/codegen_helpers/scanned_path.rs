// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use alloc::vec;
use core::fmt;

use super::scan::scan_segments_checked;

#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidPath;

/// A request path and the segment offsets produced by [`scan_segments_checked`].
///
/// # Offset-prefix invariant
///
/// `capacity` is `starts.len().min(ends.len())`, representing the available
/// offset-pair slots in the backing buffers, while `count` is the total number
/// of segments in `body` (which may be less than or greater than `capacity`).
/// Every index `< count.min(capacity)` holds that segment's ordered
/// UTF-8-boundary `(start, end)` pair within `body`; remaining slots are never
/// exposed as captures. Keeping these fields private lets generated resolvers
/// read segments and captures without emitting unsafe code.
#[doc(hidden)]
pub struct ScannedPath<'p, 's> {
    body: &'p str,
    starts: &'s [usize],
    ends: &'s [usize],
    capacity: usize,
    count: usize,
    valid: bool,
}

impl<'p> ScannedPath<'p, '_> {
    /// Returns the scanned path body.
    #[must_use]
    #[inline]
    pub const fn body(&self) -> &'p str {
        self.body
    }

    /// Returns the number of available offset-pair slots in this scan.
    ///
    /// Captured segments occupy indices below `self.count().min(self.capacity())`.
    #[must_use]
    #[inline]
    pub const fn capacity(&self) -> usize {
        self.capacity
    }

    /// Returns the total number of path segments.
    #[must_use]
    #[inline]
    pub const fn count(&self) -> usize {
        self.count
    }

    #[must_use]
    #[inline]
    pub const fn is_valid(&self) -> bool {
        self.valid
    }

    /// Returns one scanned segment.
    #[must_use]
    #[inline]
    // Guard mutations can invoke unchecked indexing with invalid synthetic
    // offsets; valid and invalid ranges are covered directly below.
    pub fn segment(&self, index: usize) -> Option<&'p str> {
        if index >= self.count || index >= self.capacity {
            return None;
        }
        // SAFETY: `index < self.count.min(self.capacity)` establishes the
        // `ScannedPath` offset-prefix invariant: `index` is within `starts`
        // and `ends`, and holds a populated offset pair for `self.body`.
        let start = unsafe { *self.starts.get_unchecked(index) };
        // SAFETY: see `start` above (`index < self.capacity <= self.ends.len()`).
        let end = unsafe { *self.ends.get_unchecked(index) };
        // SAFETY: by the `ScannedPath` offset-prefix invariant, `(start, end)`
        // is an ordered UTF-8-boundary range within `self.body`.
        Some(unsafe { self.body.get_unchecked(start..end) })
    }

    /// Returns a capture spanning the inclusive segment range `first..=last`.
    #[must_use]
    #[inline]
    pub fn capture(&self, first: usize, last: usize) -> Option<&'p str> {
        if first > last || last >= self.count || last >= self.capacity {
            return None;
        }
        // SAFETY: `first <= last < self.count.min(self.capacity)` establishes
        // the `ScannedPath` offset-prefix invariant for both indices.
        let start = unsafe { *self.starts.get_unchecked(first) };
        // SAFETY: see `start` above (`last < self.capacity <= self.ends.len()`).
        let end = unsafe { *self.ends.get_unchecked(last) };
        // SAFETY: by the `ScannedPath` offset-prefix invariant and
        // `first <= last`, `start..end` is an ordered UTF-8-boundary range in
        // `self.body`.
        Some(unsafe { self.body.get_unchecked(start..end) })
    }

    /// Returns a capture from `first` through the end of the path.
    #[must_use]
    #[inline]
    pub fn rest(&self, first: usize) -> Option<&'p str> {
        if first == self.count {
            return Some("");
        }
        // #[gamma::skip(relational.gt_to_ge, reason = "The immediately preceding first == count branch already returns Some(empty), so equality cannot reach this comparison")]
        if first > self.count {
            return None;
        }
        if first >= self.capacity {
            return None;
        }
        // SAFETY: `first < self.count.min(self.capacity)` establishes the
        // `ScannedPath` offset-prefix invariant for `first`.
        let start = unsafe { *self.starts.get_unchecked(first) };
        // SAFETY: by the `ScannedPath` offset-prefix invariant, `start` is an
        // in-bounds UTF-8 boundary in `self.body`, as is `self.body.len()`.
        Some(unsafe { self.body.get_unchecked(start..) })
    }

    /// Returns a segment capture after removing literal prefix and suffix bytes.
    #[must_use]
    #[inline]
    pub fn affix(&self, index: usize, prefix_len: usize, suffix_len: usize) -> Option<&'p str> {
        if index >= self.count || index >= self.capacity {
            return None;
        }
        // SAFETY: `index < self.count.min(self.capacity)` establishes the
        // `ScannedPath` offset-prefix invariant for `index`.
        let segment_start = unsafe { *self.starts.get_unchecked(index) };
        // SAFETY: see `segment_start` above (`index < self.capacity <= self.ends.len()`).
        let segment_end = unsafe { *self.ends.get_unchecked(index) };
        let start = segment_start.checked_add(prefix_len)?;
        let end = segment_end.checked_sub(suffix_len)?;
        if start > end || !self.body.is_char_boundary(start) || !self.body.is_char_boundary(end) {
            return None;
        }
        // SAFETY: `segment_start..segment_end` is in bounds of `self.body` by
        // the `ScannedPath` offset-prefix invariant, and `start <= end` plus
        // UTF-8 boundaries were checked above.
        Some(unsafe { self.body.get_unchecked(start..end) })
    }
}

impl fmt::Debug for ScannedPath<'_, '_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScannedPath")
            .field("body", &self.body)
            .field("count", &self.count)
            .finish_non_exhaustive()
    }
}

/// Scans `body` and returns an opaque view tying it to the resulting offsets.
#[doc(hidden)]
#[must_use]
#[inline]
pub fn scan_path<'p, 's>(body: &'p str, starts: &'s mut [usize], ends: &'s mut [usize]) -> ScannedPath<'p, 's> {
    let result = scan_segments_checked(body, starts, ends);
    ScannedPath {
        body,
        starts,
        ends,
        capacity: starts.len().min(ends.len()),
        count: result.count,
        valid: result.valid,
    }
}

/// Maximum number of path segments scanned inline on the stack before falling
/// back to heap storage.
#[doc(hidden)]
pub const INLINE_SEGMENTS: usize = 16;

/// Scans a path with bounded inline storage and invokes `resolve` with it.
#[doc(hidden)]
#[inline]
pub fn with_scanned_path<'p, R>(
    body: &'p str,
    max_segments: usize,
    resolve: impl for<'s> FnOnce(&ScannedPath<'p, 's>) -> R,
) -> Result<R, InvalidPath> {
    // #[gamma::skip(literal.int_increment, reason = "Scanning overwrites every exposed start offset and ScannedPath hides all unwritten slots")]
    let mut inline_starts = [0_usize; INLINE_SEGMENTS];
    // #[gamma::skip(literal.int_increment, reason = "Scanning overwrites every exposed end offset and ScannedPath hides all unwritten slots")]
    let mut inline_ends = [0_usize; INLINE_SEGMENTS];
    let inline_capacity = max_segments.min(INLINE_SEGMENTS);
    let path = scan_path(body, &mut inline_starts[..inline_capacity], &mut inline_ends[..inline_capacity]);
    if !path.is_valid() {
        return Err(InvalidPath);
    }
    // #[gamma::skip(logical.or_remove_left, relational.le_to_lt, reason = "The fallback scan uses min(count,max_segments) slots, exposing the identical bounded offset prefix and count; these checks only avoid a heap allocation and rescan")]
    if max_segments <= INLINE_SEGMENTS || path.count() <= INLINE_SEGMENTS {
        return Ok(resolve(&path));
    }

    let capacity = path.count().min(max_segments);
    let mut offsets = vec![0_usize; capacity * 2];
    let (starts, ends) = offsets.split_at_mut(capacity);
    let path = scan_path(body, starts, ends);
    debug_assert!(path.is_valid());
    Ok(resolve(&path))
}

#[cfg(test)]
mod tests {
    use alloc::format;
    use alloc::string::String;

    use super::*;

    #[test]
    fn exposes_only_ranges_produced_by_its_scan() {
        let mut starts = [0; 3];
        let mut ends = [0; 3];
        let path = scan_path("/a/bb/ccc", &mut starts, &mut ends);

        assert_eq!(path.count(), 3);
        assert_eq!(path.segment(1), Some("bb"));
        assert_eq!(path.capture(0, 1), Some("a/bb"));
        assert_eq!(path.rest(1), Some("bb/ccc"));
        assert_eq!(path.segment(3), None);
        assert_eq!(path.capture(2, 1), None);
    }

    #[test]
    fn affix_rejects_invalid_trimming() {
        let mut starts = [0; 1];
        let mut ends = [0; 1];
        let path = scan_path("/img-cat.png", &mut starts, &mut ends);

        assert_eq!(path.affix(0, 4, 4), Some("cat"));
        assert_eq!(path.affix(0, 20, 0), None);
    }

    #[test]
    fn invalid_manual_ranges_are_rejected_and_debugged() {
        let empty = ScannedPath {
            body: "/a",
            starts: &[],
            ends: &[],
            capacity: 0,
            count: 1,
            valid: true,
        };
        assert_eq!(empty.segment(0), None);
        assert_eq!(empty.capture(0, 0), None);
        assert_eq!(empty.rest(0), None);
        assert_eq!(empty.rest(2), None);
        assert_eq!(empty.affix(1, 0, 0), None);
        assert_eq!(format!("{empty:?}"), "ScannedPath { body: \"/a\", count: 1, .. }");
    }

    #[test]
    fn bounded_scanner_handles_paths_above_inline_route_depth() {
        let body = "/segment".repeat(20);
        let result = with_scanned_path(&body, 128, |path| (path.count(), path.segment(19).map(String::from))).expect("valid path");
        assert_eq!(result, (20, Some(String::from("segment"))));
    }

    #[test]
    fn bounded_scanner_keeps_inline_storage_for_shallow_requests() {
        let result = with_scanned_path("/one/two", 128, |path| (path.count(), path.starts.len())).expect("valid path");
        assert_eq!(result, (2, 16));
    }

    #[test]
    fn bounded_scanner_rejects_query_and_fragment_delimiters() {
        assert_eq!(with_scanned_path("/books?sort=title", 2, |_| ()), Err(InvalidPath));
        assert_eq!(with_scanned_path("/books#reviews", 2, |_| ()), Err(InvalidPath));
    }
}
