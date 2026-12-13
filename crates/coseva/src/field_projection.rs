// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Reusable field projections.
//!
//! A [`FieldProjection`] resolves the needed columns once. You then apply it
//! to each record with `project`. Header resolution runs one time, so each
//! record pays one indexed lookup per selected field.

#[cfg(all(not(any(test, feature = "std")), not(test)))]
use alloc::boxed::Box;
#[cfg(all(not(any(test, feature = "std")), not(test)))]
use alloc::vec::Vec;
#[cfg(all(not(any(test, feature = "std")), not(test)))]
use alloc::{format, string::String};
#[cfg(test)]
use core::cell::Cell;
use core::hash::{Hash, Hasher};
use core::{any, fmt, mem, slice};

use coseva_unsafe::storage;
#[cfg(any(test, feature = "serde"))]
use serde::Deserialize;
#[cfg(any(test, feature = "serde"))]
use serde::Deserializer;
#[cfg(any(test, feature = "serde"))]
use serde::Serialize;
#[cfg(any(test, feature = "serde"))]
use serde::Serializer;

use crate::engine::{HeaderLookup, wide_mapping};
#[cfg(test)]
std::thread_local! {
    static PROJECTION_CAPACITIES: Cell<(usize, usize)> = const { Cell::new((0, 0)) };
    static COLLECTION_CAPACITIES: Cell<(usize, usize)> = const { Cell::new((0, 0)) };
    static INDEX_TABLE_BYTES: Cell<usize> = const { Cell::new(0) };
    static COMPACT_GET_PROBES: Cell<usize> = const { Cell::new(0) };
}
use crate::span::ResolvedSource;
use crate::{Error, ErrorKind, TextRecord};

/// A resolved positional field projection.
///
/// ```
/// use coseva::{ByteRecord, FieldProjection};
///
/// let headers = ByteRecord::from(vec![b"city".to_vec(), b"state".to_vec(), b"pop".to_vec()]);
/// let projection = FieldProjection::from_headers(&headers, ["pop", "city"])?;
///
/// let record = ByteRecord::from(vec![b"Boston".to_vec(), b"MA".to_vec(), b"650706".to_vec()]);
/// assert_eq!(
///     record.project(&projection).collect::<Vec<_>>(),
///     [Some(&b"650706"[..]), Some(&b"Boston"[..])],
/// );
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Clone)]
pub struct FieldProjection {
    inline: [usize; 2],
    heap: Box<[usize]>,
    len: usize,
}

impl Default for FieldProjection {
    #[inline]
    fn default() -> Self {
        Self {
            // #[gamma::skip(literal.int_increment, reason = "len is zero, so neither unused inline slot can be observed")]
            inline: [0; 2],
            heap: Box::default(),
            len: 0,
        }
    }
}

impl PartialEq for FieldProjection {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.indices() == other.indices()
    }
}

impl Eq for FieldProjection {}

impl Hash for FieldProjection {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.indices().hash(state);
    }
}

impl FieldProjection {
    #[inline]
    fn one(first: usize) -> Self {
        Self {
            // #[gamma::skip(literal.int_increment, reason = "len is one, so only first is ever exposed")]
            inline: [first, 0],
            heap: Box::default(),
            len: 1,
        }
    }

    #[inline]
    fn two(values: [usize; 2]) -> Self {
        Self {
            inline: values,
            heap: Box::default(),
            len: 2,
        }
    }

    #[inline]
    fn many(indices: Box<[usize]>) -> Self {
        let len = indices.len();
        Self {
            // #[gamma::skip(literal.int_increment, reason = "heap projections never read inline slots")]
            inline: [0; 2],
            heap: indices,
            len,
        }
    }
}

const MAX_DEBUG_PROJECTION_INDICES: usize = 16;

impl fmt::Debug for FieldProjection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = any::type_name::<Self>()
            .rsplit("::")
            .next()
            .expect("rsplit on a string slice always yields at least one segment");
        let indices = self.indices();
        if indices.len() <= MAX_DEBUG_PROJECTION_INDICES {
            f.debug_struct(name).field("indices", &indices).finish()
        } else {
            struct TruncatedIndices<'a>(&'a [usize]);
            impl fmt::Debug for TruncatedIndices<'_> {
                fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                    let mut list = f.debug_list();
                    list.entries(&self.0[..MAX_DEBUG_PROJECTION_INDICES]);
                    list.finish_non_exhaustive()
                }
            }
            f.debug_struct(name)
                .field("len", &indices.len())
                .field("indices", &TruncatedIndices(indices))
                .finish()
        }
    }
}

impl AsRef<[usize]> for FieldProjection {
    fn as_ref(&self) -> &[usize] {
        self.indices()
    }
}

#[cfg(any(test, feature = "serde"))]
impl Serialize for FieldProjection {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        Serialize::serialize(self.indices(), serializer)
    }
}

#[cfg(any(test, feature = "serde"))]
impl<'de> Deserialize<'de> for FieldProjection {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let indices = Vec::<usize>::deserialize(deserializer)?;
        Ok(Self::new(indices))
    }
}

impl FieldProjection {
    /// Select fields by zero-based location.
    ///
    /// ```
    /// use coseva::{ByteRecord, FieldProjection};
    ///
    /// let projection = FieldProjection::new([2, 0]);
    /// let record = ByteRecord::from(vec![b"Boston".to_vec(), b"MA".to_vec(), b"650706".to_vec()]);
    /// assert_eq!(
    ///     record.project(&projection).collect::<Vec<_>>(),
    ///     [Some(&b"650706"[..]), Some(&b"Boston"[..])],
    /// );
    /// ```
    #[must_use]
    pub fn new(indices: impl IntoIterator<Item = usize>) -> Self {
        let mut iter = indices.into_iter();
        let Some(first) = iter.next() else {
            // #[gamma::skip(return_value.default, reason = "the replacement calls the identical Default implementation")]
            return Self::default();
        };
        let Some(second) = iter.next() else {
            return Self::one(first);
        };
        let Some(third) = iter.next() else {
            return Self::two([first, second]);
        };
        let (lower, _) = iter.size_hint();
        let mut collected = Vec::with_capacity(lower.saturating_add(3));
        #[cfg(test)]
        let initial_capacity = collected.capacity();
        collected.push(first);
        collected.push(second);
        collected.push(third);
        collected.extend(iter);
        #[cfg(test)]
        PROJECTION_CAPACITIES.set((initial_capacity, collected.capacity()));
        Self::many(collected.into_boxed_slice())
    }

    /// Resolve names against a sequence of headers.
    ///
    /// The headers can come from any byte-like sequence, so `&ByteRecord`,
    /// `&TextRecord`, and a plain array of names all work.
    ///
    /// Each requested name must occur exactly once. If duplicate headers are
    /// intentional, use positional projection.
    ///
    /// ```
    /// use coseva::{ByteRecord, FieldProjection};
    ///
    /// let headers = ["city", "state", "pop"];
    /// let projection = FieldProjection::from_headers(headers, ["pop", "city"])?;
    /// assert_eq!(projection.indices(), &[2, 0]);
    ///
    /// // A name that is not present is an error.
    /// assert!(FieldProjection::from_headers(headers, ["area"]).is_err());
    /// # Ok::<(), coseva::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns an error for missing or duplicate requested headers.
    pub fn from_headers<H, N>(headers: H, names: N) -> Result<Self, Error>
    where
        H: IntoIterator,
        H::Item: AsRef<[u8]>,
        N: IntoIterator,
        N::Item: AsRef<[u8]>,
    {
        let headers = headers.into_iter();
        let mut names = names.into_iter();
        let Some(first_name) = names.next() else {
            return Ok(Self::default());
        };
        let Some(second_name) = names.next() else {
            let index = resolve_one_name(headers, first_name.as_ref())?;
            return Ok(Self::one(index));
        };
        let Some(third_name) = names.next() else {
            let indices = resolve_two_names(headers, first_name.as_ref(), second_name.as_ref())?;
            return Ok(Self::two(indices));
        };
        from_headers_many(headers, first_name, second_name, third_name, names)
    }

    /// Selected source positions.
    #[must_use]
    #[inline(always)]
    #[expect(clippy::inline_always, reason = "inlining lets per-record projection loops hoist the index slice")]
    pub const fn indices(&self) -> &[usize] {
        if self.len <= 2 {
            self.inline.split_at(self.len).0
        } else {
            &self.heap
        }
    }

    /// Number of selected fields.
    #[inline]
    #[must_use]
    pub const fn len(&self) -> usize {
        self.len
    }

    /// Whether no fields are selected.
    #[inline]
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }
}

#[inline(never)]
fn from_headers_many<H, N>(
    headers: H,
    first_name: N::Item,
    second_name: N::Item,
    third_name: N::Item,
    rest: N,
) -> Result<FieldProjection, Error>
where
    H: Iterator,
    H::Item: AsRef<[u8]>,
    N: Iterator,
    N::Item: AsRef<[u8]>,
{
    let headers: Vec<_> = headers.collect();
    let mut collected = Vec::with_capacity(rest.size_hint().0.saturating_add(3));
    collected.push(first_name);
    collected.push(second_name);
    collected.push(third_name);
    collected.extend(rest);
    #[cfg(test)]
    COLLECTION_CAPACITIES.set((headers.capacity(), collected.capacity()));
    from_headers_bytes(&headers, &collected)
}

fn from_headers_bytes<H, N>(headers: &[H], names: &[N]) -> Result<FieldProjection, Error>
where
    H: AsRef<[u8]>,
    N: AsRef<[u8]>,
{
    match resolution_strategy(headers, names) {
        ResolutionStrategy::Empty => Ok(FieldProjection::default()),
        ResolutionStrategy::One => {
            let index = resolve_one_name(headers.iter(), names[0].as_ref())?;
            Ok(FieldProjection::one(index))
        }
        ResolutionStrategy::Two => {
            let indices = resolve_two_names(headers.iter(), names[0].as_ref(), names[1].as_ref())?;
            Ok(FieldProjection::two(indices))
        }
        ResolutionStrategy::Scan => Ok(FieldProjection::from_vec(resolve_names_scan(headers, names)?)),
        ResolutionStrategy::Indexed => Ok(FieldProjection::from_vec(resolve_names_indexed(headers, names)?)),
    }
}

impl FieldProjection {
    #[inline]
    fn from_vec(indices: Vec<usize>) -> Self {
        match *indices.as_slice() {
            [first] => Self::one(first),
            [first, second] => Self::two([first, second]),
            _ => Self::many(indices.into_boxed_slice()),
        }
    }
}

#[inline(always)]
#[expect(
    clippy::inline_always,
    reason = "inlining length-first short header equality avoids per-header calls in wide scans"
)]
fn short_eq(left: &[u8], right: &[u8]) -> bool {
    let len = left.len();
    if len != right.len() {
        return false;
    }
    if len >= 4 {
        // #[gamma::skip(relational.le_to_lt, literal.int_decrement, reason = "an eight-byte name is also compared completely by the following two eight-byte slices")]
        if len <= 8 {
            return left[len - 4..] == right[len - 4..] && left[..4] == right[..4];
        }
        // #[gamma::skip(cond.always_false, relational.le_to_lt, literal.int_decrement, literal.int_to_one, literal.int_to_zero, reason = "whole-name equality below is equivalent to the two overlapping eight-byte comparisons for these lengths")]
        if len <= 16 {
            return left[len - 8..] == right[len - 8..] && left[..8] == right[..8];
        }
        // #[gamma::skip(logical.and_remove_left, reason = "full slice equality already implies equal eight-byte suffixes")]
        return left[len - 8..] == right[len - 8..] && left == right;
    }
    len == 0 || (left[len - 1] == right[len - 1] && left[0] == right[0] && left[len >> 1] == right[len >> 1])
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ResolutionStrategy {
    Empty,
    One,
    Two,
    Scan,
    Indexed,
}

fn resolution_strategy<H, N>(headers: &[H], names: &[N]) -> ResolutionStrategy {
    match names.len() {
        0 => ResolutionStrategy::Empty,
        1 => ResolutionStrategy::One,
        2 => ResolutionStrategy::Two,
        _ if wide_mapping(names.len(), headers.len()) => ResolutionStrategy::Indexed,
        _ => ResolutionStrategy::Scan,
    }
}

fn resolve_one_name<H>(headers: H, name: &[u8]) -> Result<usize, Error>
where
    H: Iterator,
    H::Item: AsRef<[u8]>,
{
    let mut found = None;
    for (index, header) in headers.enumerate() {
        if short_eq(header.as_ref(), name) && found.replace(index).is_some() {
            return Err(header_error(ErrorKind::DuplicateHeader, name));
        }
    }
    found.ok_or_else(|| header_error(ErrorKind::MissingHeader, name))
}

fn resolve_two_names<H>(headers: H, first_name: &[u8], second_name: &[u8]) -> Result<[usize; 2], Error>
where
    H: Iterator,
    H::Item: AsRef<[u8]>,
{
    if short_eq(first_name, second_name) {
        let index = resolve_one_name(headers, first_name)?;
        return Ok([index, index]);
    }
    let mut first = None;
    let mut second = None;
    let mut first_duplicate = false;
    let mut second_duplicate = false;
    for (index, header) in headers.enumerate() {
        let header = header.as_ref();
        if short_eq(header, first_name) {
            if first.replace(index).is_some() {
                first_duplicate = true;
            }
        } else if short_eq(header, second_name) && second.replace(index).is_some() {
            second_duplicate = true;
        }
    }

    Ok([
        resolved_name(first, first_duplicate, first_name)?,
        resolved_name(second, second_duplicate, second_name)?,
    ])
}

fn resolved_name(index: Option<usize>, duplicate: bool, name: &[u8]) -> Result<usize, Error> {
    if duplicate {
        Err(header_error(ErrorKind::DuplicateHeader, name))
    } else {
        index.ok_or_else(|| header_error(ErrorKind::MissingHeader, name))
    }
}

fn header_error(kind: ErrorKind, name: &[u8]) -> Error {
    let qualifier = match kind {
        ErrorKind::DuplicateHeader => "duplicate",
        _ => "missing",
    };
    let (display, field_name) = if let Ok(text) = core::str::from_utf8(name) {
        (format!("{qualifier} projected header {text:?}"), String::from(text))
    } else {
        let escaped = format!("{}", name.escape_ascii());
        (format!("{qualifier} projected header \"{escaped}\""), escaped)
    };
    Error::detailed(kind, display).with_field_name(field_name)
}

/// Resolve each requested name by scanning the headers once per name.
///
/// Linear in `names × headers` and avoids building a temporary header lookup
/// table (allocating only the output index vector), making it the right choice
/// for a sparse projection. Each name must occur exactly once: no match is a
/// missing header and more than one is a duplicate.
fn resolve_names_scan<H, N>(headers: &[H], names: &[N]) -> Result<Vec<usize>, Error>
where
    H: AsRef<[u8]>,
    N: AsRef<[u8]>,
{
    let mut indices = Vec::with_capacity(names.len());
    for name in names {
        let name = name.as_ref();
        let mut found = None;
        for (index, header) in headers.iter().enumerate() {
            if short_eq(header.as_ref(), name) && found.replace(index).is_some() {
                return Err(header_error(ErrorKind::DuplicateHeader, name));
            }
        }
        let first = found.ok_or_else(|| header_error(ErrorKind::MissingHeader, name))?;
        indices.push(first);
    }
    Ok(indices)
}

/// Resolve each requested name through a temporary header lookup for wide
/// projections where scanning every header per name is quadratic.
///
/// Uses a compact 8-byte-slot open-addressed table when headers fit in `u32`
/// and stay within the probe limit. Otherwise it falls back to
/// [`HeaderLookup`], which switches to a sorted index on adversarial
/// collisions or duplicates to bound worst-case time.
fn resolve_names_indexed<H, N>(headers: &[H], names: &[N]) -> Result<Vec<usize>, Error>
where
    H: AsRef<[u8]>,
    N: AsRef<[u8]>,
{
    if let Some(result) = resolve_names_indexed_compact(headers, names) {
        return result;
    }
    let name_of = |column: usize| headers[column].as_ref();
    let mut lookup = HeaderLookup::default();
    lookup.rebuild_with(headers.len(), name_of);
    #[cfg(test)]
    INDEX_TABLE_BYTES.set(INDEX_TABLE_BYTES.get().max(lookup.allocated_bytes()));

    let mut indices = Vec::with_capacity(names.len());
    for name in names {
        let name = name.as_ref();
        match lookup.get_with(name, name_of) {
            [] => return Err(header_error(ErrorKind::MissingHeader, name)),
            &[index] => indices.push(index),
            _ => return Err(header_error(ErrorKind::DuplicateHeader, name)),
        }
    }
    Ok(indices)
}

#[inline]
fn hash_compact_name(name: &[u8]) -> u64 {
    const SEED: u64 = 0x51_7c_c1_b7_27_22_0a_95;
    let len = name.len();
    if (4..=8).contains(&len) {
        let first = u32::from_le_bytes([name[0], name[1], name[2], name[3]]);
        let last = u32::from_le_bytes([name[len - 4], name[len - 3], name[len - 2], name[len - 1]]);
        let word = u64::from(first) | (u64::from(last) << 32);
        return (word ^ (len as u64)).wrapping_mul(SEED);
    }
    crate::engine::hash_header_name(name)
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "columns < u32::MAX is verified before building the compact table"
)]
fn resolve_names_indexed_compact<H, N>(headers: &[H], names: &[N]) -> Option<Result<Vec<usize>, Error>>
where
    H: AsRef<[u8]>,
    N: AsRef<[u8]>,
{
    const PROBE_LIMIT: usize = 64;

    let columns = headers.len();
    let cap = compact_table_capacity(columns)?;
    let mask = cap - 1;
    let shift = u64::BITS - cap.trailing_zeros();
    let mut slots = alloc::vec![(0_u32, 0_u32); cap];
    #[cfg(test)]
    INDEX_TABLE_BYTES.set(INDEX_TABLE_BYTES.get().max(slots.capacity() * mem::size_of::<(u32, u32)>()));

    for (column, header) in headers.iter().enumerate() {
        let name = header.as_ref();
        let hash = hash_compact_name(name);
        let key = (hash as u32) | 1;
        let mut slot = (hash >> shift) as usize;
        let mut inserted = false;
        for _ in 0..PROBE_LIMIT {
            let entry = &mut slots[slot];
            if entry.0 == 0 {
                *entry = (key, column as u32);
                inserted = true;
                break;
            }
            if entry.0 == key && short_eq(headers[entry.1 as usize].as_ref(), name) {
                return None;
            }
            slot = (slot + 1) & mask;
        }
        if !inserted {
            return None;
        }
    }

    let mut indices = Vec::with_capacity(names.len());
    for name in names {
        let name = name.as_ref();
        let hash = hash_compact_name(name);
        let key = (hash as u32) | 1;
        let mut slot = (hash >> shift) as usize;
        let mut resolved = None;
        for _ in 0..PROBE_LIMIT {
            let (stored, column) = slots[slot];
            #[cfg(test)]
            COMPACT_GET_PROBES.set(COMPACT_GET_PROBES.get() + 1);
            if stored == 0 {
                break;
            }
            if stored == key && short_eq(headers[column as usize].as_ref(), name) {
                resolved = Some(column as usize);
                break;
            }
            slot = (slot + 1) & mask;
        }
        match resolved {
            Some(index) => indices.push(index),
            None => return Some(Err(header_error(ErrorKind::MissingHeader, name))),
        }
    }
    Some(Ok(indices))
}

fn compact_table_capacity(columns: usize) -> Option<usize> {
    if columns == 0 || columns >= u32::MAX as usize {
        return None;
    }
    let cap = columns.checked_mul(2)?.checked_next_power_of_two()?;
    let bytes = cap.checked_mul(mem::size_of::<(u32, u32)>())?;
    isize::try_from(bytes).is_ok().then_some(cap)
}

#[derive(Clone, Debug)]
enum ProjectionCursor<'projection> {
    Inline { a: usize, b: usize, rem: u8 },
    Slice(slice::Iter<'projection, usize>),
}

impl ProjectionCursor<'_> {
    #[inline(always)]
    #[expect(clippy::inline_always, reason = "inlining lets callers unswitch and unroll 2-column projections")]
    fn next(&mut self) -> Option<usize> {
        match *self {
            Self::Inline { ref mut a, b, ref mut rem } => {
                if *rem == 0 {
                    return None;
                }
                let index = *a;
                *a = b;
                *rem -= 1;
                Some(index)
            }
            Self::Slice(ref mut iter) => iter.next().copied(),
        }
    }

    #[inline]
    fn next_back(&mut self) -> Option<usize> {
        match *self {
            Self::Inline { a, ref mut b, ref mut rem } => match *rem {
                0 => None,
                1 => {
                    *rem = 0;
                    Some(a)
                }
                _ => {
                    *rem = 1;
                    Some(*b)
                }
            },
            Self::Slice(ref mut iter) => iter.next_back().copied(),
        }
    }

    #[inline]
    fn len(&self) -> usize {
        match *self {
            Self::Inline { rem, .. } => usize::from(rem),
            Self::Slice(ref iter) => iter.len(),
        }
    }
}

impl FieldProjection {
    #[inline(always)]
    #[expect(clippy::inline_always, reason = "inlining exposes the 2-column inline cursor for loop unswitching")]
    fn cursor(&self) -> ProjectionCursor<'_> {
        if self.len == 2 {
            ProjectionCursor::Inline {
                a: self.inline[0],
                b: self.inline[1],
                rem: 2,
            }
        } else {
            ProjectionCursor::Slice(self.indices().iter())
        }
    }

    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "inlining keeps ProjectedFields small enough for callers to inline"
    )]
    fn iter_indices(&self) -> slice::Iter<'_, usize> {
        self.indices().iter()
    }
}

/// Iterator over the byte fields selected by a [`FieldProjection`].
///
/// Yields one item per selected position, in projection order. A position past
/// the end of the record yields `None`, so short records never silently shift
/// the remaining fields.
///
/// When projecting a borrowed [`Record`](crate::Record), yielded slices remain
/// valid only for that record's borrow of the current input buffer, reader
/// refill window, or parser scratch storage. Copy the selected fields or
/// materialize an owned record to retain data across reader advances.
///
/// For a worked example, see [`FieldProjection`].
#[derive(Clone, Debug)]
pub struct ProjectedFields<'projection, 'record> {
    indices: slice::Iter<'projection, usize>,
    source: ResolvedSource<'record>,
}

impl<'projection, 'record> ProjectedFields<'projection, 'record> {
    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "inlining lets callers hoist projection indices and fold the source variant"
    )]
    pub(crate) fn new(projection: &'projection FieldProjection, source: ResolvedSource<'record>) -> Self {
        Self {
            indices: projection.iter_indices(),
            source,
        }
    }
}

impl<'record> Iterator for ProjectedFields<'_, 'record> {
    type Item = Option<&'record [u8]>;

    // gamma::skip(fn_value.some, reason = "returning Some without advancing indices leaves the iterator unexhausted so collection never terminates")
    #[cfg_attr(not(coverage_nightly), inline(always))]
    #[cfg_attr(coverage_nightly, inline(never))]
    #[expect(clippy::inline_always, reason = "inlining lets per-record consumers fold the source variant")]
    fn next(&mut self) -> Option<Self::Item> {
        let &index = self.indices.next()?;
        Some(self.source.get(index))
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.indices.size_hint()
    }
}

impl DoubleEndedIterator for ProjectedFields<'_, '_> {
    #[inline]
    fn next_back(&mut self) -> Option<Self::Item> {
        let &index = self.indices.next_back()?;
        Some(self.source.get(index))
    }
}

impl ExactSizeIterator for ProjectedFields<'_, '_> {}

/// Iterator over the string fields selected by a [`FieldProjection`].
///
/// Yields one item per selected position, in projection order. A position past
/// the end of the record yields `None`, so short records never silently shift
/// the remaining fields.
/// For a worked example, see [`FieldProjection`].
#[derive(Clone, Debug)]
pub struct ProjectedTextFields<'projection, 'record> {
    indices: ProjectionCursor<'projection>,
    fields: storage::Utf8FieldsRef<'record>,
}

impl<'projection, 'record> ProjectedTextFields<'projection, 'record> {
    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "inlining lets callers hoist projection indices out of per-record loops"
    )]
    pub(crate) fn new(projection: &'projection FieldProjection, record: &'record TextRecord) -> Self {
        Self {
            indices: projection.cursor(),
            fields: record.fields_ref(),
        }
    }
}

impl<'record> Iterator for ProjectedTextFields<'_, 'record> {
    type Item = Option<&'record str>;

    // gamma::skip(fn_value.some, reason = "returning Some without advancing indices leaves the iterator unexhausted so collection never terminates")
    #[inline(always)]
    #[expect(clippy::inline_always, reason = "inlining eliminates per-field iterator call overhead")]
    fn next(&mut self) -> Option<Self::Item> {
        let index = self.indices.next()?;
        Some(self.fields.get(index))
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        let len = self.indices.len();
        (len, Some(len))
    }
}

impl DoubleEndedIterator for ProjectedTextFields<'_, '_> {
    #[inline]
    fn next_back(&mut self) -> Option<Self::Item> {
        let index = self.indices.next_back()?;
        Some(self.fields.get(index))
    }
}

impl ExactSizeIterator for ProjectedTextFields<'_, '_> {}

#[cfg(test)]
mod tests {
    use core::iter;
    use std::collections::VecDeque;

    use super::*;
    fn nine_byte_name_with_hash(hash: u64) -> [u8; 9] {
        let seed = 0x517c_c1b7_2722_0a95_u64;
        let mut inverse = seed;
        for _ in 0..5 {
            inverse = inverse.wrapping_mul(2_u64.wrapping_sub(seed.wrapping_mul(inverse)));
        }
        let first = (hash.wrapping_mul(inverse) ^ u64::from(b'q') ^ 9)
            .rotate_right(5)
            .wrapping_mul(inverse);
        let mut name = [b'q'; 9];
        name[..8].copy_from_slice(&first.to_le_bytes());
        name
    }

    #[test]
    fn exact_sized_projections_collect_without_growing_or_overallocating_the_temporary_vector() {
        let projection = FieldProjection::new([4, 0, 4, 2, 1]);
        assert_eq!(projection.indices(), [4, 0, 4, 2, 1]);
        assert_eq!(PROJECTION_CAPACITIES.get(), (projection.len(), projection.len()));
        for names in [vec!["b"], vec!["b", "a"]] {
            COLLECTION_CAPACITIES.set((0, 0));
            let projection = FieldProjection::from_headers(["a", "b"], &names).unwrap();
            assert_eq!(projection.indices(), if names.len() == 1 { &[1][..] } else { &[1, 0][..] });
            assert_eq!(COLLECTION_CAPACITIES.get(), (0, 0));
        }
    }

    #[test]
    fn a_single_collected_name_preserves_missing_and_duplicate_errors() {
        for (headers, name, kind, message) in [
            (
                ["a", "b"],
                "absent",
                ErrorKind::MissingHeader,
                "field absent: missing projected header \"absent\"",
            ),
            (
                ["a", "a"],
                "a",
                ErrorKind::DuplicateHeader,
                "field a: duplicate projected header \"a\"",
            ),
        ] {
            let names = iter::once(name).filter(|_| true);
            let error = FieldProjection::from_headers(headers, names).unwrap_err();
            assert_eq!(error.kind(), kind);
            assert_eq!(error.to_string(), message);
        }
    }

    #[test]
    fn compact_resolution_uses_half_width_slots_and_only_reads_matching_fingerprints() {
        use core::cell::Cell;
        struct Counted<'a> {
            bytes: &'a [u8],
            reads: &'a Cell<usize>,
        }
        impl AsRef<[u8]> for Counted<'_> {
            fn as_ref(&self) -> &[u8] {
                self.reads.set(self.reads.get() + 1);
                self.bytes
            }
        }
        let names = [
            nine_byte_name_with_hash(2),
            nine_byte_name_with_hash(4),
            nine_byte_name_with_hash(6),
        ];
        let reads = Cell::new(0);
        let headers = names.iter().map(|bytes| Counted { bytes, reads: &reads }).collect::<Vec<_>>();
        INDEX_TABLE_BYTES.set(0);
        assert_eq!(resolve_names_indexed(&headers, &[names[2]]).unwrap(), [2]);
        assert_eq!(reads.get(), headers.len() + 1);
        assert_eq!(
            INDEX_TABLE_BYTES.get(),
            compact_table_capacity(headers.len()).unwrap() * mem::size_of::<(u32, u32)>()
        );
        let extreme = nine_byte_name_with_hash(u64::MAX);
        assert_eq!(resolve_names_indexed_compact(&[extreme], &[extreme]).unwrap().unwrap(), [0]);
    }

    #[test]
    fn compact_queries_stop_on_vacancy_success_and_the_exact_probe_limit() {
        for count in [1, 64] {
            let cap = compact_table_capacity(count).unwrap();
            let shift = 64 - cap.trailing_zeros();
            let headers = (0..count)
                .map(|slot| nine_byte_name_with_hash(((slot as u64) << shift) | 2))
                .collect::<Vec<_>>();
            let absent = nine_byte_name_with_hash(if count == 1 { (1 << shift) | 4 } else { 4 });
            COMPACT_GET_PROBES.set(0);
            let error = resolve_names_indexed_compact(&headers, &[absent]).unwrap().unwrap_err();
            assert_eq!(error.kind(), ErrorKind::MissingHeader);
            assert_eq!(COMPACT_GET_PROBES.get(), count);
            COMPACT_GET_PROBES.set(0);
            assert_eq!(resolve_names_indexed_compact(&headers, &[headers[0]]).unwrap().unwrap(), [0]);
            assert_eq!(COMPACT_GET_PROBES.get(), 1);
        }
    }

    #[test]
    fn indexed_projection_handles_empty_short_binary_and_long_names_without_hash_aliasing() {
        let mut headers: Vec<Vec<u8>> = (0_u8..=96)
            .map(|len| (0..len).map(|i| i.wrapping_mul(37).wrapping_add(len)).collect())
            .collect();
        headers.extend([b"abcde".to_vec(), b"abcdE".to_vec(), b"Abcde".to_vec()]);
        let names: Vec<_> = headers.iter().rev().collect();
        let expected: Vec<_> = (0..headers.len()).rev().collect();
        assert_eq!(resolve_names_indexed(&headers, &names).unwrap(), expected);
        assert_eq!(
            resolve_names_indexed(&headers, &[b"missing".as_slice()]).unwrap_err().kind(),
            ErrorKind::MissingHeader
        );
        for duplicate in [0, 1, 3, 4, 5, 7, 8, 9, 96] {
            let mut repeated = headers.clone();
            repeated.push(headers[duplicate].clone());
            assert_eq!(
                resolve_names_indexed(&repeated, &[&headers[duplicate]]).unwrap_err().kind(),
                ErrorKind::DuplicateHeader
            );
        }
    }

    #[test]
    fn inline_projection_cursors_exhaust_correctly_in_every_mixed_direction() {
        let projection = FieldProjection::from_vec(vec![7, 3]);
        for backwards_first in [false, true] {
            let mut cursor = projection.cursor();
            assert_eq!(cursor.len(), 2);
            assert_eq!(
                if backwards_first { cursor.next_back() } else { cursor.next() },
                Some(if backwards_first { 3 } else { 7 })
            );
            assert_eq!(cursor.len(), 1);
            assert_eq!(
                if backwards_first { cursor.next() } else { cursor.next_back() },
                Some(if backwards_first { 7 } else { 3 })
            );
            assert_eq!(cursor.len(), 0);
            assert_eq!(cursor.next_back(), None);
            assert_eq!(cursor.next(), None);
            assert_eq!(cursor.next_back(), None);
        }
    }

    #[test]
    fn projected_text_debug_and_clones_preserve_remaining_inline_cursor_state() {
        let record = TextRecord::from(["a", "b", "c", "d", "e", "f", "g", "h"].map(str::to_owned).to_vec());
        let projection = FieldProjection::new([7, 3]);
        let mut fields = record.project(&projection);
        assert!(!format!("{fields:?}").is_empty());
        let mut cloned = fields.clone();
        assert_eq!(fields.next(), Some(Some("h")));
        assert_eq!(fields.size_hint(), (1, Some(1)));
        assert!(!format!("{fields:?}").is_empty());
        assert_eq!(cloned.next_back(), Some(Some("d")));
        assert_eq!(cloned.next(), Some(Some("h")));
        assert_eq!(cloned.next(), None);
        assert_eq!(fields.next_back(), Some(Some("d")));
        assert_eq!(fields.next(), None);
        assert_eq!(fields.size_hint(), (0, Some(0)));
        assert!(!format!("{fields:?}").is_empty());
    }

    #[test]
    fn compact_resolution_exposes_success_missing_duplicate_and_empty_outcomes() {
        assert!(resolve_names_indexed_compact::<&str, &str>(&[], &["missing"]).is_none());
        for width in 1..=20 {
            let headers: Vec<_> = (0..100).map(|column| format!("{column:03}{}", "x".repeat(width))).collect();
            let names = [&headers[99], &headers[0], &headers[37], &headers[99]];
            assert_eq!(
                resolve_names_indexed_compact(&headers, &names)
                    .expect("compact table fits")
                    .expect("unique names"),
                [99, 0, 37, 99]
            );
            let error = resolve_names_indexed_compact(&headers, &["absent"])
                .expect("compact missing result")
                .expect_err("missing header");
            assert_eq!(error.kind(), ErrorKind::MissingHeader);
            assert!(error.to_string().contains("absent"));
            let mut duplicate = headers.clone();
            duplicate[99] = duplicate[0].clone();
            assert!(resolve_names_indexed_compact(&duplicate, &names).is_none());
        }
    }

    #[test]
    fn collected_projections_preserve_hash_equality_order_and_double_ended_cursors() {
        #[derive(Default)]
        struct RecordingHasher(Vec<Vec<u8>>);

        impl Hasher for RecordingHasher {
            fn finish(&self) -> u64 {
                0
            }

            fn write(&mut self, bytes: &[u8]) {
                self.0.push(bytes.to_vec());
            }
        }

        fn hash_input(projection: &FieldProjection) -> Vec<Vec<u8>> {
            let mut state = RecordingHasher::default();
            projection.hash(&mut state);
            state.0
        }
        let choices = [
            vec![],
            vec![7],
            vec![7, 3],
            vec![3, 7],
            vec![7, 3, 11],
            vec![7, 3, 12],
            vec![7, 3, 12, 9],
            vec![7, 3, 12, 9, 5],
        ];
        let projections: Vec<_> = choices.iter().cloned().map(FieldProjection::from_vec).collect();
        for (i, projection) in projections.iter().enumerate() {
            let rebuilt = FieldProjection::new(choices[i].iter().copied());
            assert_eq!(projection, &rebuilt);
            assert_eq!(hash_input(projection), hash_input(&rebuilt));
            assert_eq!(
                format!("{projection:?}"),
                format!("FieldProjection {{ indices: {:?} }}", choices[i])
            );
            for other in projections.iter().skip(i + 1) {
                assert_ne!(projection, other);
                assert_ne!(hash_input(projection), hash_input(other));
            }
            let mut cursor = projection.cursor();
            let mut expected = VecDeque::from(choices[i].clone());
            for step in 0..choices[i].len() + 2 {
                assert_eq!(cursor.len(), expected.len());
                if step % 2 == 0 {
                    assert_eq!(cursor.next_back(), expected.pop_back());
                } else {
                    assert_eq!(cursor.next(), expected.pop_front());
                }
            }
            assert_eq!(cursor.next_back(), None);
            assert_eq!(cursor.next(), None);
        }
    }

    #[test]
    fn unknown_length_iterators_skip_collection_for_zero_one_and_two_names() {
        let headers = ["a", "b", "c", "d"];
        for (names, expected, should_collect) in [
            (vec![], vec![], false),
            (vec!["c"], vec![2], false),
            (vec!["d", "a"], vec![3, 0], false),
            (vec!["d", "b", "a"], vec![3, 1, 0], true),
            (vec!["d", "c", "b", "a"], vec![3, 2, 1, 0], true),
        ] {
            let mut inner = names.into_iter();
            let unbounded = iter::from_fn(|| inner.next());
            assert_eq!(unbounded.size_hint(), (0, None));
            COLLECTION_CAPACITIES.set((0, 0));
            let projection = FieldProjection::from_headers(headers, unbounded).expect("known names");
            assert_eq!(projection.indices(), expected);
            if should_collect {
                assert!(COLLECTION_CAPACITIES.get().0 >= headers.len());
                assert!(COLLECTION_CAPACITIES.get().1 >= expected.len());
            } else {
                assert_eq!(COLLECTION_CAPACITIES.get(), (0, 0));
            }
        }

        for (hdrs, names, kind) in [
            (["a", "b"].as_slice(), vec!["a", "missing"], ErrorKind::MissingHeader),
            (["a", "a"].as_slice(), vec!["a", "a"], ErrorKind::DuplicateHeader),
            (["a", "b", "c"].as_slice(), vec!["a", "b", "missing"], ErrorKind::MissingHeader),
            (["a", "b", "a"].as_slice(), vec!["a", "b", "c"], ErrorKind::DuplicateHeader),
        ] {
            let mut inner = names.into_iter();
            let unbounded = iter::from_fn(|| inner.next());
            let error = FieldProjection::from_headers(hdrs, unbounded).unwrap_err();
            assert_eq!(error.kind(), kind);
        }
    }

    #[test]
    fn compact_lookup_keeps_equal_fingerprints_and_repeated_requests_distinct() {
        let headers: Vec<_> = (0..160).map(|index| format!("same{index:04}")).collect();
        let requested = [
            headers[159].as_str(),
            headers[0].as_str(),
            headers[80].as_str(),
            headers[159].as_str(),
        ];
        let resolved = resolve_names_indexed(&headers, &requested).expect("known names");
        assert_eq!(resolved, [159, 0, 80, 159]);
        let error = resolve_names_indexed(&headers, &["same9999"]).expect_err("absent name");
        assert_eq!(error.kind(), ErrorKind::MissingHeader);
        assert!(error.to_string().contains("same9999"));
    }

    #[test]
    fn compact_lookup_duplicates_fall_back_without_rejecting_unrequested_names() {
        let headers = ["present", "repeat", "other", "repeat"];
        assert_eq!(
            resolve_names_indexed(&headers, &["other", "present"]).expect("unique requests"),
            [2, 0],
        );
        let error = resolve_names_indexed(&headers, &["repeat"]).expect_err("the requested header is duplicated");
        assert_eq!(error.kind(), ErrorKind::DuplicateHeader);
        assert!(error.to_string().contains("repeat"));
        let error = resolve_names_indexed(&headers, &["absent"]).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::MissingHeader);
        assert_eq!(error.field_name(), Some("absent"));
        assert_eq!(error.to_string(), "field absent: missing projected header \"absent\"");

        let raw_missing = FieldProjection::from_headers([b"a".as_slice()], [b"\xff\xfe".as_slice()]).unwrap_err();
        assert_eq!(raw_missing.kind(), ErrorKind::MissingHeader);
        assert_eq!(raw_missing.field_name(), Some(r"\xff\xfe"));
        assert!(raw_missing.to_string().contains(r"\xff\xfe"));
    }

    #[test]
    fn projection_names_survive_a_long_compact_collision_chain() {
        let columns = 65usize;
        let cap = (2 * columns).next_power_of_two();
        let shift = u64::BITS - cap.trailing_zeros();
        let headers: Vec<_> = (0..=u16::MAX)
            .map(|index| format!("head{index:04x}"))
            .filter(|name| hash_compact_name(name.as_bytes()) >> shift == 0)
            .take(columns)
            .collect();
        assert_eq!(headers.len(), columns, "enough colliding header names");
        let requested = [&headers[64], &headers[32], &headers[0]];
        assert_eq!(
            resolve_names_indexed(&headers, &requested).expect("bounded collision fallback"),
            [64, 32, 0],
        );
    }

    #[test]
    fn compact_table_capacity_rejects_unrepresentable_columns_without_allocating() {
        for columns in [0, u32::MAX as usize, usize::MAX] {
            assert_eq!(compact_table_capacity(columns), None);
        }
        for (columns, capacity) in [
            (1, 2),
            (2, 4),
            (3, 8),
            (4, 8),
            (5, 16),
            (63, 128),
            (64, 128),
            (65, 256),
            (128, 256),
            (129, 512),
        ] {
            assert_eq!(compact_table_capacity(columns), Some(capacity));
        }
    }

    #[test]
    fn compact_resolution_stops_at_the_exact_adversarial_probe_limit() {
        // Fixed distinct names collide in a 256-slot table; generating them with
        // hash_compact_name here would let a mutated hash redefine the test input.
        let columns = [
            95, 157, 594, 656, 717, 777, 839, 901, 1342, 1404, 1841, 2086, 2608, 3356, 3512, 3574, 4077, 4201, 4516, 4766, 5141, 5203,
            5265, 5448, 5951, 6013, 6450, 6512, 7561, 7876, 8121, 8183, 8320, 8381, 8443, 8503, 8565, 8880, 9068, 9375, 9690, 9750, 9812,
            9874, 10315, 10622, 11020, 11082, 11176, 11238, 12430, 12867, 12929, 12990, 13112, 13174, 13489, 13677, 14114, 14176, 14359,
            14421, 14881, 15103, 15602,
        ];
        let headers: Vec<_> = columns.iter().map(|column| format!("head{column:04x}")).collect();
        for count in [63, 64] {
            let names = [&headers[count - 1], &headers[0], &headers[count / 2]];
            assert_eq!(
                resolve_names_indexed_compact(&headers[..count], &names)
                    .expect("within the probe budget")
                    .unwrap(),
                [count - 1, 0, count / 2]
            );
        }
        let names = [&headers[64], &headers[0], &headers[32]];
        assert!(
            resolve_names_indexed_compact(&headers, &names).is_none(),
            "the sixty-fifth colliding header must select the bounded fallback"
        );
        assert_eq!(resolve_names_indexed(&headers, &names).unwrap(), [64, 0, 32]);
    }

    #[test]
    fn compact_resolution_bounds_collisions_at_the_short_name_lower_boundary() {
        let columns = [
            771, 801, 994, 1065, 1437, 2316, 2346, 2438, 2539, 2799, 3506, 3536, 3800, 3830, 3919, 3949, 3979, 4280, 4310, 4340, 4429,
            4459, 5430, 5460, 5490, 5520, 5784, 5855, 6562, 6592, 6822, 6941, 6971, 7164, 7942, 7972, 8002, 8452, 8482, 8512, 8776, 9118,
            9997, 10027, 10220, 11187, 11217, 11481, 11511, 11630, 11660, 13141, 13171, 13201, 13242, 13465, 13566, 14243, 14273, 14537,
            14567, 14686, 14716, 14746, 15623,
        ];
        let headers: Vec<_> = columns.iter().map(|column| format!("{column:04x}")).collect();
        let names = [&headers[63], &headers[0], &headers[32]];
        assert_eq!(
            resolve_names_indexed_compact(&headers[..64], &names)
                .expect("sixty-four colliding four-byte names fit the probe budget")
                .unwrap(),
            [63, 0, 32]
        );
        let names = [&headers[64], &headers[0], &headers[32]];
        assert!(resolve_names_indexed_compact(&headers, &names).is_none());
        assert_eq!(resolve_names_indexed(&headers, &names).unwrap(), [64, 0, 32]);
    }

    #[test]
    fn compact_resolution_bounds_binary_clusters_at_both_hash_wrap_boundaries() {
        // Independent fixed byte words create clusters at each end of the table;
        // deriving inputs with the hash under test would hide changes to routing.
        const INPUT_MULTIPLIER: u64 = 0x2040_003d_7809_70bd;
        for base in [0_u64, u64::MAX - 64] {
            let headers: Vec<_> = (0..=64)
                .map(|offset| ((base + offset).wrapping_mul(INPUT_MULTIPLIER) ^ 8).to_le_bytes())
                .collect();
            let names = [headers[63], headers[0], headers[32]];
            assert_eq!(
                resolve_names_indexed_compact(&headers[..64], &names)
                    .expect("sixty-four colliding binary names fit the probe budget")
                    .unwrap(),
                [63, 0, 32]
            );
            let names = [headers[64], headers[0], headers[32]];
            assert!(resolve_names_indexed_compact(&headers, &names).is_none());
            assert_eq!(resolve_names_indexed(&headers, &names).unwrap(), [64, 0, 32]);
        }
    }

    #[test]
    fn nine_byte_names_differing_only_in_the_middle_do_not_exhaust_compact_probing() {
        let headers: Vec<_> = (0..=64)
            .map(|middle| [b'a', b'b', b'c', b'd', middle, b'w', b'x', b'y', b'z'])
            .collect();
        let names = [headers[64], headers[0], headers[32]];
        assert_eq!(
            resolve_names_indexed_compact(&headers, &names)
                .expect("nine-byte hashing must include the middle byte")
                .unwrap(),
            [64, 0, 32]
        );
    }

    #[test]
    fn short_header_equality_checks_both_ends_and_every_interior_byte() {
        for len in 0..=33 {
            let header: Vec<_> = (0..len).map(|index| b'a' + (index % 26)).collect();
            assert!(short_eq(&header, &header));
            let mut longer = header.clone();
            longer.push(b'x');
            assert!(!short_eq(&header, &longer));
            assert!(!short_eq(&longer, &header));
            for index in 0..header.len() {
                let mut other = header.clone();
                other[index] ^= 0x80;
                assert!(!short_eq(&header, &other), "len={len}, index={index}");
            }
        }
    }

    #[test]
    fn two_name_resolution_preserves_the_first_requested_error() {
        let error = resolve_two_names([b"present".as_slice()].into_iter(), b"absent", b"absent")
            .expect_err("the repeated requested name is absent");
        assert_eq!(error.kind(), ErrorKind::MissingHeader);
        assert!(error.to_string().contains("absent"));
    }

    #[test]
    fn collected_name_resolution_preserves_sparse_and_indexed_positions() {
        let headers = ["a", "b", "c"];
        for (names, indices) in [
            (vec![], vec![]),
            (vec!["c"], vec![2]),
            (vec!["c", "a"], vec![2, 0]),
            (vec!["c", "b", "a"], vec![2, 1, 0]),
        ] {
            let projection = from_headers_bytes(&headers, &names).expect("known names");
            assert_eq!(projection.indices(), indices);
        }
        let owned: Vec<_> = (0..128).map(|column| format!("column{column}")).collect();
        let headers: Vec<_> = owned.iter().map(String::as_str).collect();
        let names = [headers[96], headers[0], headers[64], headers[32]];
        let projection = from_headers_bytes(&headers, &names).expect("indexed name lookup");
        assert_eq!(projection.indices(), [96, 0, 64, 32]);
    }

    #[test]
    fn resolution_strategy_holds_each_exact_width_boundary() {
        let strategy = |header_count: usize, name_count: usize| {
            let headers = vec![b"header".as_slice(); header_count];
            let names = vec![b"name".as_slice(); name_count];
            resolution_strategy(&headers, &names)
        };
        assert_eq!(strategy(2, 0), ResolutionStrategy::Empty);
        assert_eq!(strategy(1_024, 1), ResolutionStrategy::One);
        assert_eq!(strategy(1_025, 1), ResolutionStrategy::One);
        assert_eq!(strategy(512, 2), ResolutionStrategy::Two);
        assert_eq!(strategy(513, 2), ResolutionStrategy::Two);
        assert_eq!(strategy(200, 3), ResolutionStrategy::Scan);
        assert_eq!(strategy(96, 4), ResolutionStrategy::Scan);
        assert_eq!(strategy(97, 4), ResolutionStrategy::Indexed);
    }

    #[test]
    fn projection_types_preserve_auto_traits() {
        use core::panic::{RefUnwindSafe, UnwindSafe};

        const fn assert_traits<T: Send + Sync + Unpin + UnwindSafe + RefUnwindSafe>() {}

        assert_traits::<FieldProjection>();
        assert_traits::<ProjectedFields<'_, '_>>();
        assert_traits::<ProjectedTextFields<'_, '_>>();
    }

    #[test]
    fn debug_truncates_large_field_projections() {
        let projection = FieldProjection::from_vec((0..20).collect());
        let formatted = format!("{projection:?}");
        assert!(formatted.contains("len: 20"), "{formatted}");
        assert!(formatted.contains("15, ..]"), "{formatted}");
        assert!(!formatted.contains("16"), "{formatted}");
    }
}
