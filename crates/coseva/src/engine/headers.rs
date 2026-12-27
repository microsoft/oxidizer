// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Header discovery, lookup, and typed-mapping caching.

#[cfg(not(any(test, feature = "std")))]
use alloc::string::String;
use alloc::sync::Arc;
#[cfg(not(any(test, feature = "std")))]
use alloc::vec::Vec;
use core::fmt;

use super::{Engine, FieldAliases, NO_OFFSET, resolve_decode_mapping, resolve_decode_mapping_indexed, wide_mapping};
use crate::byte_record::ByteRecord;
use crate::config::FieldCount;
use crate::error::{Error, ErrorKind};
use crate::format::Dynamic;
use crate::line::rebase_record;
use crate::search::find1;
#[cfg(test)]
mod remediation_tests;

#[derive(Clone, Eq, PartialEq)]
pub(crate) enum TypedMapping {
    Identity,
    Mapped(Arc<[usize]>),
}

impl fmt::Debug for TypedMapping {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Identity => f.write_str("Identity"),
            Self::Mapped(columns) => f.debug_tuple("Mapped").field(&columns.len()).finish(),
        }
    }
}

/// Convert a resolved source mapping into a [`TypedMapping`].
///
/// Collapses the identity case so an in-order target that names every column
/// avoids storing and applying an index mapping. The resolution itself — scan
/// or indexed — happens in the engine, which owns the reusable header lookup
/// the indexed path needs.
fn typed_mapping_from(source_mapping: Vec<usize>, header_len: usize) -> TypedMapping {
    if source_mapping.len() == header_len && source_mapping.iter().enumerate().all(|(target, &source)| target == source) {
        return TypedMapping::Identity;
    }
    // A mapped target remaps field access over the already-parsed borrowed
    // record without building a separate projected record.
    TypedMapping::Mapped(source_mapping.into())
}

impl Engine {
    /// Establish the headers and bring the Serde header cache up to date.
    ///
    /// Runs once per record on the Serde path, so the whole check has to fold
    /// into a single test. `SerdeCacheState::Ready` implies
    /// `headers_initialized`, which is why this does not simply call
    /// `ensure_headers` and then test a second flag: on the second and every
    /// later record neither the header check nor the sync check is reached.
    #[cfg(any(test, feature = "serde"))]
    #[inline]
    pub(super) fn ensure_headers_synced(&mut self, input: &[u8]) -> Result<(), Error> {
        if self.serde_cache.is_ready() {
            return Ok(());
        }
        self.sync_headers(input)
    }

    #[cfg(any(test, feature = "serde"))]
    #[cold]
    fn sync_headers(&mut self, input: &[u8]) -> Result<(), Error> {
        self.ensure_headers(input)?;
        self.serde_cache.sync(self.header_record.as_ref());
        Ok(())
    }

    #[inline]
    pub(crate) fn ensure_headers(&mut self, input: &[u8]) -> Result<(), Error> {
        if self.failed {
            return Err(self.error(input, ErrorKind::ParserFailed, self.location));
        }
        if self.headers_initialized {
            return Ok(());
        }
        self.initialize_headers(input)
    }

    #[cold]
    fn initialize_headers(&mut self, input: &[u8]) -> Result<(), Error> {
        if self.consume_first_record {
            // Heuristic preallocation: cap terminator sampling at 4 KiB so
            // large bodies do not scale header allocation, skip scanning for
            // short inputs (<= 128 bytes), and estimate field count at ~4 bytes
            // per field with floors of 8 fields and 32 bytes.
            let mut header = if input.len() <= 128 {
                ByteRecord::with_capacity((input.len() / 4).max(8), input.len().max(32))
            } else {
                let line_end = find1(
                    self.dialect.record_ending.byte(),
                    // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "a terminator newly included at index 4096 returns 4096, exactly the existing no-match fallback")]
                    &input[..input.len().min(4096)],
                )
                .unwrap_or_else(|| input.len().min(4096));
                ByteRecord::with_capacity((line_end / 4).max(8), line_end.max(32))
            };
            self.header_record = self
                .read_physical_storage::<Dynamic>(input, header.storage_mut(), true)?
                .then_some(header);
            self.on_headers_changed();
        }
        self.headers_initialized = true;
        Ok(())
    }

    /// Arrange to read the header record again when a seek to `byte` lands at
    /// or before its start (`byte <= headers.byte_range().start`), so a
    /// discovered header is not replayed as data.
    ///
    /// A bookmark taken before the first read names the start of the input,
    /// which is at or before where the header record begins (for example,
    /// before or after a detected BOM). Seeking back there clears
    /// `headers_initialized` and returns `true` so the next read rediscovers
    /// the header record.
    pub(crate) fn rediscover_headers_from(&mut self, byte: usize) -> bool {
        let replays = self.consume_first_record
            && self
                .header_record
                .as_ref()
                .is_some_and(|headers| byte <= headers.byte_range().start);
        if replays {
            self.headers_initialized = false;
        }
        replays
    }

    /// Whether the header policy has been applied to the input.
    pub(crate) const fn headers_settled(&self) -> bool {
        self.headers_initialized
    }

    /// Move a header record parsed from a window onto stream coordinates.
    pub(crate) fn rebase_header_record(&mut self, consumed: usize) {
        if let Some(headers) = &mut self.header_record {
            rebase_record(headers, consumed);
        }
    }

    /// Discard everything derived from the header record.
    ///
    /// Called whenever the headers change. The lookup is only invalidated here,
    /// not rebuilt; see `header_lookup` for why.
    pub(super) fn on_headers_changed(&mut self) {
        self.header_lookup.clear();
        self.header_lookup_ready = bool::default();
        self.typed_mapping = None;
        self.filter_column = None;
        #[cfg(any(test, feature = "serde"))]
        self.serde_cache.invalidate();
    }

    /// The name-to-column lookup, building it if this is the first read since
    /// the headers changed.
    fn header_slots(&mut self, name: &[u8]) -> &[usize] {
        self.ensure_header_lookup();
        match &self.header_record {
            Some(headers) => self.header_lookup.get(headers, name),
            None => &[],
        }
    }

    /// Build the name-to-column lookup over the current headers, once per header
    /// change.
    ///
    /// The map is built on demand rather than eagerly; see the `header_lookup`
    /// field for why. Typed decode reaches this only when a wide type crosses
    /// the indexing threshold, so a narrow struct never builds it.
    fn ensure_header_lookup(&mut self) {
        if !self.header_lookup_ready {
            self.header_lookup_ready = true;
            if let Some(headers) = &self.header_record {
                self.header_lookup.rebuild(headers);
            }
        }
    }

    /// The cached column for `name`, if one was resolved for this header
    /// record.
    ///
    /// Filtering asks once per record it accepts, and the answer cannot change
    /// while the headers stand, so the hash, collision walk and comparison
    /// against the header record happen once per run instead.
    #[inline]
    pub(crate) fn cached_filter_column(&self, name: &[u8]) -> Option<usize> {
        let (cached, column) = self.filter_column.as_ref()?;
        (cached.as_slice() == name).then_some(*column)
    }

    /// Remember `column` as the answer for `name`.
    ///
    /// Reached once per run, or once more whenever the predicate or the
    /// headers change.
    #[cold]
    pub(super) fn store_filter_column(&mut self, name: &[u8], column: usize) {
        match &mut self.filter_column {
            Some((cached, slot)) => {
                cached.clear();
                cached.extend_from_slice(name);
                *slot = column;
            }
            slot => *slot = Some((name.to_vec(), column)),
        }
    }

    /// The column a filter on the header `name` tests, or `None` when no
    /// column carries the name.
    ///
    /// # Errors
    ///
    /// Returns a parse error when discovering first-record headers fails, and
    /// [`ErrorKind::DuplicateHeader`] when more than one column carries
    /// `name`: a filter testing one of them would accept a record on a value
    /// that a reader of the other column never sees.
    #[inline]
    pub(crate) fn named_filter_column(&mut self, input: &[u8], name: &[u8]) -> Result<Option<usize>, Error> {
        match self.cached_filter_column(name) {
            Some(column) => Ok(Some(column)),
            None => self.resolve_named_filter_column(input, name),
        }
    }

    /// [`Self::named_filter_column`] past a cache miss, caching what it
    /// resolves.
    #[cold]
    pub(crate) fn resolve_named_filter_column(&mut self, input: &[u8], name: &[u8]) -> Result<Option<usize>, Error> {
        self.ensure_headers(input)?;
        let column = match *self.header_slots(name) {
            [] => return Ok(None),
            [column] => column,
            [first, repeated, ..] => {
                let header = String::from_utf8_lossy(name).into_owned();
                return Err(Error::detailed(
                    ErrorKind::DuplicateHeader,
                    alloc::format!("duplicate header {header:?} at columns {first} and {repeated}"),
                )
                .with_field_index(repeated)
                .with_field_name(header));
            }
        };
        self.store_filter_column(name, column);
        Ok(Some(column))
    }

    pub(crate) fn resolve_typed_mapping(
        &mut self,
        input: &[u8],
        names: &'static [&'static str],
        aliases: FieldAliases,
    ) -> Result<TypedMapping, Error> {
        self.ensure_headers(input)?;
        if let Some(mapping) = self.cached_typed_mapping(names, aliases) {
            return Ok(mapping);
        }
        let mapping = self.compute_typed_mapping(names, aliases).map_err(|error| {
            let location = if self.cursor_start == NO_OFFSET {
                self.location(input)
            } else {
                Self::record_error_location(input, self.line_base, self.line_origin, self.cursor_start, self.cursor_index)
            };
            error.at(location)
        })?;
        self.typed_mapping = Some((names, aliases, mapping.clone()));
        Ok(mapping)
    }

    /// Resolve a fresh typed mapping against the current headers.
    ///
    /// A wide type against a wide header resolves through the reusable header
    /// lookup rather than scanning every header once per name; a narrow type or
    /// a sparse projection keeps the direct scan without building the header
    /// lookup. Both paths preserve the same duplicate, alias, missing-column,
    /// and ambiguity semantics.
    fn compute_typed_mapping(&mut self, names: &'static [&'static str], aliases: FieldAliases) -> Result<TypedMapping, Error> {
        let Some(header_len) = self.header_record.as_ref().map(ByteRecord::len) else {
            return Ok(TypedMapping::Identity);
        };
        let source = if wide_mapping(names.len(), header_len) {
            self.ensure_header_lookup();
            let headers = self
                .header_record
                .as_ref()
                .expect("header_record was checked above and ensure_header_lookup leaves it in place");
            resolve_decode_mapping_indexed(headers, &self.header_lookup, names, aliases)?
        } else {
            let headers = self
                .header_record
                .as_ref()
                .expect("header_record was checked above before entering the narrow scan");
            resolve_decode_mapping(headers, names, aliases)?
        };
        Ok(typed_mapping_from(source, header_len))
    }

    #[inline]
    pub(super) fn prepare_line_mapping(
        &mut self,
        input: &[u8],
        names: &'static [&'static str],
        aliases: FieldAliases,
    ) -> Result<(), Error> {
        if self.headers_initialized
            && let Some((cached_names, cached_aliases, _)) = &self.typed_mapping
            && Self::cached_identity_matches(cached_names, cached_aliases, names, aliases)
        {
            return Ok(());
        }
        self.resolve_optional_typed_mapping(input, names, aliases).map(drop)
    }

    #[inline]
    pub(crate) fn resolve_optional_typed_mapping(
        &mut self,
        input: &[u8],
        names: &'static [&'static str],
        aliases: FieldAliases,
    ) -> Result<TypedMapping, Error> {
        // Decoding resolves a mapping per record even though it only changes
        // when the headers do, so the cache is consulted before anything else
        // and `ensure_headers` is not repeated on the way to the slow path.
        if self.headers_initialized
            && let Some(mapping) = self.cached_typed_mapping(names, aliases)
        {
            return Ok(mapping);
        }
        self.ensure_headers(input)?;
        if self.header_record.is_none() {
            Ok(TypedMapping::Identity)
        } else {
            self.resolve_typed_mapping(input, names, aliases)
        }
    }

    /// Return the cached mapping when it was built for these names.
    ///
    /// The aliases join the key because two types can share one deduplicated
    /// names constant while resolving different columns through it. A derived
    /// type hands over the same static slices on every record, so comparing
    /// their addresses settles the steady state without reading a name.
    #[inline]
    fn cached_typed_mapping(&mut self, names: &'static [&'static str], aliases: FieldAliases) -> Option<TypedMapping> {
        match &self.typed_mapping {
            // #[gamma::skip(match_guard.always_false, tag = "equivalent", reason = "identical static slices also compare equal in recache_typed_mapping, which rewrites identical references and clones the same mapping")]
            Some((cached_names, cached_aliases, mapping))
                if Self::cached_identity_matches(cached_names, cached_aliases, names, aliases) =>
            {
                Some(mapping.clone())
            }
            Some(_) => self.recache_typed_mapping(names, aliases),
            None => None,
        }
    }

    /// Re-key the cached mapping when equal names arrived at a new address.
    #[cold]
    fn recache_typed_mapping(&mut self, names: &'static [&'static str], aliases: FieldAliases) -> Option<TypedMapping> {
        let (cached_names, cached_aliases, mapping) = self.typed_mapping.as_mut()?;
        if *cached_names != names || *cached_aliases != aliases {
            return None;
        }
        *cached_names = names;
        *cached_aliases = aliases;
        Some(mapping.clone())
    }

    /// Return the currently stored header record without parsing input.
    #[must_use]
    pub(crate) fn header_record(&self) -> Option<&ByteRecord> {
        self.header_record.as_ref()
    }

    /// Return the configured or discovered headers.
    ///
    /// # Errors
    ///
    /// Returns a parse error when discovering first-record headers fails.
    #[cfg(test)]
    pub(crate) fn headers(&mut self, input: &[u8]) -> Result<Option<&ByteRecord>, Error> {
        self.ensure_headers(input)?;
        Ok(self.header_record.as_ref())
    }

    /// Return all matching column indices without discovering headers.
    ///
    /// Returns an empty slice when headers have not yet settled or when no
    /// settled header matches `name`, and a one-element slice for a unique
    /// match.
    ///
    /// Builds the lookup index lazily on the first settled lookup.
    pub(crate) fn settled_header_indices(&mut self, name: impl AsRef<[u8]>) -> &[usize] {
        if !self.headers_initialized {
            return &[];
        }
        self.header_slots(name.as_ref())
    }

    /// Resolve the lowest-numbered column carrying the requested header name.
    ///
    /// # Errors
    ///
    /// Returns a parse error when discovering first-record headers fails.
    pub(crate) fn header_index(&mut self, input: &[u8], name: impl AsRef<[u8]>) -> Result<Option<usize>, Error> {
        self.ensure_headers(input)?;
        Ok(self.header_slots(name.as_ref()).first().copied())
    }

    /// Resolve every duplicate header with the requested name.
    ///
    /// # Errors
    ///
    /// Returns a parse error when discovering first-record headers fails.
    #[cfg(test)]
    pub(crate) fn header_indices(&mut self, input: &[u8], name: impl AsRef<[u8]>) -> Result<&[usize], Error> {
        self.ensure_headers(input)?;
        Ok(self.header_slots(name.as_ref()))
    }

    /// Whether this parser uses discovered or caller-provided headers.
    #[must_use]
    pub(crate) fn has_headers(&self) -> bool {
        self.consume_first_record || self.header_record.is_some()
    }

    /// Replace the header record without consuming input.
    ///
    /// Subsequent named decoding uses this record, and the next input record
    /// is treated as data.
    pub(crate) fn set_headers(&mut self, headers: ByteRecord) {
        if self.field_count == FieldCount::MatchFirst {
            self.expected_fields = Some(headers.len());
        }
        self.consume_first_record = bool::default();
        self.header_record = Some(headers);
        self.headers_initialized = true;
        self.on_headers_changed();
    }
}

#[cfg(test)]
mod tests {
    use core::ptr;

    use super::*;
    use crate::config::{Dialect, Limits, ParserSettings};

    fn record(names: &[&str]) -> ByteRecord {
        names.iter().map(|name| name.as_bytes()).collect()
    }

    #[test]
    fn test_headers_coverage_paths() {
        static NAMES_A: &[&str] = &["a", "b"];
        static NAMES_B: &[&str] = &["a", "b"];
        static NAMES_C: &[&str] = &["c", "d"];
        static ALIASES_A: &[&[&str]] = &[&["alt_a"], &[]];
        static ALIASES_B: &[&[&str]] = &[&["alt_a"], &[]];
        static WIDE_NAMES: &[&str] = &[
            "col_0", "col_1", "col_2", "col_3", "col_4", "col_5", "col_6", "col_7", "col_8", "col_9",
        ];

        let input = b"a,b\n1,2\n";
        let mut engine = Engine::from_config(input, ParserSettings::headed(Dialect::default(), Limits::DEFAULT));
        // cached_typed_mapping when typed_mapping is None
        let mut fresh_engine = Engine::from_config(input, ParserSettings::headed(Dialect::default(), Limits::DEFAULT));
        assert!(fresh_engine.cached_typed_mapping(NAMES_A, &[]).is_none());
        engine.store_filter_column(b"col1", 0);
        engine.store_filter_column(b"col2", 1);
        assert_eq!(engine.cached_filter_column(b"col2"), Some(1));

        // set_headers with MatchFirst
        let mut settings = ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT);
        settings.field_count = FieldCount::MatchFirst;
        let mut engine2 = Engine::from_config(input, settings);
        let mut headers = ByteRecord::new();
        headers.push_field(b"h1");
        headers.push_field(b"h2");
        engine2.set_headers(headers);
        assert_eq!(engine2.expected_fields, Some(2));

        // Assert resolved typed mappings and missing-column error across cache
        // hit, alias change, and miss paths.
        assert_eq!(
            engine.resolve_typed_mapping(input, NAMES_A, ALIASES_A).unwrap(),
            TypedMapping::Identity
        );
        assert_eq!(
            engine.resolve_typed_mapping(input, NAMES_A, ALIASES_A).unwrap(),
            TypedMapping::Identity
        );
        assert_eq!(engine.resolve_typed_mapping(input, NAMES_A, &[]).unwrap(), TypedMapping::Identity);
        assert_eq!(
            engine.resolve_typed_mapping(input, NAMES_B, ALIASES_B).unwrap(),
            TypedMapping::Identity
        );
        let missing_error = engine.resolve_typed_mapping(input, NAMES_C, &[]).unwrap_err();
        assert_eq!(missing_error.kind(), ErrorKind::MissingHeader);
        assert_eq!(missing_error.field_name(), Some("c"));
        // Test recache_typed_mapping when typed_mapping is None
        let mut fresh_engine = Engine::from_config(input, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        assert!(fresh_engine.recache_typed_mapping(NAMES_A, &[]).is_none());

        // headers, header_index, header_indices
        assert!(engine.headers(input).unwrap().is_some());
        assert_eq!(engine.header_index(input, "a").unwrap(), Some(0));
        assert_eq!(engine.header_indices(input, "a").unwrap(), &[0]);
        let mut unheaded = Engine::from_config(input, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        unheaded.headers_initialized = false;
        unheaded.ensure_headers(input).unwrap();
        assert_eq!(unheaded.compute_typed_mapping(NAMES_A, &[]).unwrap(), TypedMapping::Identity);
        assert_eq!(
            unheaded.resolve_optional_typed_mapping(input, NAMES_A, &[]).unwrap(),
            TypedMapping::Identity
        );

        // header_index, header_indices, has_headers
        assert_eq!(engine.header_index(input, "a").unwrap(), Some(0));
        assert_eq!(engine.header_indices(input, "a").unwrap(), &[0]);
        assert_eq!(engine.header_indices(input, "missing").unwrap(), &[] as &[usize]);
        assert!(engine.has_headers());

        #[cfg(any(test, feature = "serde"))]
        {
            let mut fresh_serde_eng = Engine::from_config(input, ParserSettings::headed(Dialect::default(), Limits::DEFAULT));
            fresh_serde_eng.ensure_headers_synced(input).unwrap();
            // call again when serde_ready is true
            fresh_serde_eng.ensure_headers_synced(input).unwrap();
        }

        // wide_mapping test in compute_typed_mapping
        let mut wide_hdr_eng = Engine::from_config(b"", ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        let mut wide_hdr = ByteRecord::new();
        for i in 0..20 {
            wide_hdr.push_field(format!("col_{i}").as_bytes());
        }
        wide_hdr_eng.header_record = Some(wide_hdr);
        wide_hdr_eng.compute_typed_mapping(WIDE_NAMES, &[]).unwrap();

        // resolve_optional_typed_mapping when headers_initialized is false and header_record is present
        let mut uninit_eng = Engine::from_config(input, ParserSettings::headed(Dialect::default(), Limits::DEFAULT));
        uninit_eng.headers_initialized = false;
        uninit_eng.resolve_optional_typed_mapping(input, NAMES_A, &[]).unwrap();

        // Error paths when ensure_headers fails
        let bad_hdr_input = b"\"unterminated header";
        let bad_engine = || Engine::from_config(bad_hdr_input, ParserSettings::headed(Dialect::default(), Limits::DEFAULT));
        bad_engine().headers(bad_hdr_input).unwrap_err();
        bad_engine().header_index(bad_hdr_input, "a").unwrap_err();
        bad_engine().header_indices(bad_hdr_input, "a").unwrap_err();
        bad_engine().resolve_typed_mapping(bad_hdr_input, NAMES_A, &[]).unwrap_err();
        bad_engine()
            .resolve_optional_typed_mapping(bad_hdr_input, NAMES_A, &[])
            .unwrap_err();
        #[cfg(any(test, feature = "serde"))]
        {
            assert!(bad_engine().ensure_headers_synced(bad_hdr_input).is_err());
        }
    }

    #[test]
    fn header_changes_invalidate_every_derived_cache() {
        static NAMES: &[&str] = &["old"];

        let old_headers = record(&["old"]);
        let mut engine = Engine::from_config(b"", ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        engine.header_lookup.rebuild(&old_headers);
        engine.header_lookup_ready = true;
        engine.typed_mapping = Some((NAMES, &[], TypedMapping::Identity));
        engine.store_filter_column(b"old", 0);
        #[cfg(any(test, feature = "serde"))]
        {
            engine.serde_cache.sync(Some(&old_headers));
        }

        engine.on_headers_changed();

        assert_eq!(engine.header_lookup.get(&old_headers, b"old"), &[] as &[usize]);
        assert!(!engine.header_lookup_ready);
        assert!(engine.typed_mapping.is_none());
        assert!(engine.filter_column.is_none());
        #[cfg(any(test, feature = "serde"))]
        assert!(!engine.serde_cache.is_ready());
    }

    #[test]
    fn discovered_headers_initialize_without_leaving_stale_caches() {
        static NAMES: &[&str] = &["stale"];

        let input = b"left,right\n1,2\n";
        let stale_headers = record(&["stale"]);
        let mut engine = Engine::from_config(input, ParserSettings::headed(Dialect::default(), Limits::DEFAULT));
        engine.header_lookup.rebuild(&stale_headers);
        engine.header_lookup_ready = true;
        engine.typed_mapping = Some((NAMES, &[], TypedMapping::Identity));
        engine.store_filter_column(b"stale", 0);

        engine.ensure_headers(input).expect("header record parses");

        let headers = engine.header_record.as_ref().expect("headers discovered");
        assert_eq!(headers.get(0), Some(&b"left"[..]));
        assert_eq!(headers.get(1), Some(&b"right"[..]));
        assert_eq!(engine.header_lookup.get(&stale_headers, b"stale"), &[] as &[usize]);
        assert!(!engine.header_lookup_ready);
        assert!(engine.typed_mapping.is_none());
        assert!(engine.filter_column.is_none());
    }

    #[test]
    fn unheaded_header_initialization_does_not_consume_the_first_record() {
        let input = b"a,b\n1,2\n";
        let mut engine = Engine::from_config(input, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));

        engine.ensure_headers(input).expect("unheaded setup succeeds");

        assert!(engine.headers_initialized);
        assert!(engine.header_record.is_none());
        assert_eq!(engine.location, 0);
    }

    #[test]
    fn header_lookup_builds_once_and_records_readiness() {
        let mut engine = Engine::from_config(b"", ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        engine.set_headers(record(&["alpha"]));

        engine.ensure_header_lookup();
        assert!(engine.header_lookup_ready);
        assert_eq!(
            engine.header_lookup.get(engine.header_record.as_ref().expect("headers"), b"alpha"),
            &[0]
        );

        engine.header_lookup.clear();
        engine.ensure_header_lookup();
        assert_eq!(
            engine.header_lookup.get(engine.header_record.as_ref().expect("headers"), b"alpha"),
            &[] as &[usize],
            "a ready lookup must not be rebuilt"
        );
    }

    #[test]
    fn replacing_a_cached_filter_column_reuses_its_name_allocation() {
        let mut engine = Engine::from_config(b"", ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        engine.store_filter_column(b"a deliberately long cached column name", 0);
        let original = engine.filter_column.as_ref().expect("filter cache").0.as_ptr();

        engine.store_filter_column(b"short", 3);

        let (name, column) = engine.filter_column.as_ref().expect("filter cache");
        assert_eq!(name, b"short");
        assert_eq!(*column, 3);
        assert_eq!(name.as_ptr(), original);
    }

    #[test]
    fn typed_mapping_cache_records_hits_and_rekeys_equal_content() {
        static ALIAS: &[&str] = &["legacy"];
        static EMPTY: &[&str] = &[];
        static FIRST_NAMES: [&str; 2] = ["a", "b"];
        static SECOND_NAMES: [&str; 2] = ["a", "b"];
        static ALIASES_ONE: [&[&str]; 2] = [ALIAS, EMPTY];
        static ALIASES_TWO: [&[&str]; 2] = [ALIAS, EMPTY];
        static SWAPPED: [&[&str]; 2] = [EMPTY, ALIAS];

        let first_names = &FIRST_NAMES[..];
        let second_names = &SECOND_NAMES[..];
        let aliases_one = &ALIASES_ONE[..];
        let aliases_two = &ALIASES_TWO[..];
        let mut engine = Engine::from_config(b"", ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        engine.set_headers(record(&["a", "b"]));

        let mapping = engine.resolve_typed_mapping(b"", first_names, &[]).expect("mapping resolves");
        assert_eq!(mapping, TypedMapping::Identity);
        assert!(engine.typed_mapping.is_some());
        assert_eq!(engine.cached_typed_mapping(first_names, &[]), Some(TypedMapping::Identity));

        engine.typed_mapping = Some((first_names, aliases_one, TypedMapping::Identity));
        assert_eq!(engine.cached_typed_mapping(second_names, aliases_two), Some(TypedMapping::Identity));
        let (cached_names, cached_aliases, _) = engine.typed_mapping.as_ref().expect("mapping recached");
        assert!(ptr::eq(cached_names.as_ptr(), second_names.as_ptr()));
        assert!(ptr::eq(cached_aliases.as_ptr(), aliases_two.as_ptr()));

        // The names at the cached address are not the whole key.
        let swapped: FieldAliases = &SWAPPED;
        assert!(engine.cached_typed_mapping(second_names, swapped).is_none());
        assert!(engine.cached_typed_mapping(second_names, &[]).is_none());

        let different: &'static [&'static str] = &["a", "different"];
        assert!(engine.cached_typed_mapping(different, aliases_two).is_none());
    }

    #[test]
    fn optional_mapping_without_headers_does_not_create_a_cache_entry() {
        static NAMES: &[&str] = &["a"];

        let mut engine = Engine::from_config(b"a\n", ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        assert_eq!(
            engine.resolve_optional_typed_mapping(b"a\n", NAMES, &[]).expect("unheaded mapping"),
            TypedMapping::Identity
        );
        assert!(engine.typed_mapping.is_none());
    }

    #[test]
    fn wide_mapping_path_follows_both_threshold_boundaries() {
        fn numbered_headers(count: usize) -> ByteRecord {
            let mut headers = ByteRecord::new();
            for index in 0..count {
                headers.push_field(format!("c{index:04}").as_bytes());
            }
            headers
        }

        fn numbered_names(count: usize) -> &'static [&'static str] {
            static NAMES: [&str; 5] = ["c0000", "c0001", "c0002", "c0003", "c0004"];
            &NAMES[..count]
        }

        let mut above = Engine::from_config(b"", ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        above.set_headers(numbered_headers(1025));
        above
            .compute_typed_mapping(numbered_names(1), &[])
            .expect("one name across 1025 headers resolves");
        assert!(!above.header_lookup_ready);
        above
            .compute_typed_mapping(numbered_names(2), &[])
            .expect("two names across 1025 headers resolve without an index");
        assert!(!above.header_lookup_ready);
        above
            .compute_typed_mapping(numbered_names(3), &[])
            .expect("three names across 1025 headers resolve");
        assert!(above.header_lookup_ready);

        let mut at = Engine::from_config(b"", ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        at.set_headers(numbered_headers(50));
        at.compute_typed_mapping(numbered_names(5), &[])
            .expect("five of fifty headers resolve");
        assert!(!at.header_lookup_ready);
    }

    #[test]
    fn set_headers_sets_policy_state_and_only_matches_width_when_requested() {
        let input = b"data\n";
        let mut flexible_settings = ParserSettings::headed(Dialect::default(), Limits::DEFAULT);
        flexible_settings.field_count = FieldCount::Flexible;
        let mut flexible = Engine::from_config(input, flexible_settings);
        flexible.set_headers(record(&["a", "b"]));
        assert_eq!(flexible.expected_fields, None);
        assert!(!flexible.consume_first_record);
        assert!(flexible.headers_initialized);

        let mut matching_settings = ParserSettings::headed(Dialect::default(), Limits::DEFAULT);
        matching_settings.field_count = FieldCount::MatchFirst;
        let mut matching = Engine::from_config(input, matching_settings);
        matching.set_headers(record(&["a", "b", "c"]));
        assert_eq!(matching.expected_fields, Some(3));
        assert!(!matching.consume_first_record);
        assert!(matching.headers_initialized);
    }

    #[cfg(any(test, feature = "serde"))]
    #[test]
    fn serde_header_sync_short_circuits_and_marks_readiness() {
        let bad_input = b"\"unterminated";
        let mut already_ready = Engine::from_config(bad_input, ParserSettings::headed(Dialect::default(), Limits::DEFAULT));
        already_ready.serde_cache.sync(None);
        assert!(
            already_ready.ensure_headers_synced(bad_input).is_ok(),
            "a ready Serde cache must not parse headers again"
        );

        let input = b"a,b\n1,2\n";
        let mut fresh = Engine::from_config(input, ParserSettings::headed(Dialect::default(), Limits::DEFAULT));
        fresh.ensure_headers_synced(input).expect("fresh Serde headers sync");
        assert!(fresh.serde_cache.is_ready());
        assert!(fresh.headers_initialized);
    }
}

#[cfg(test)]
mod mapping_tests {
    use std::sync::LazyLock;

    use super::*;
    use crate::engine::HeaderLookup;

    /// A header record over `names`, copying nothing the test cannot spare.
    fn headers(names: &[&str]) -> ByteRecord {
        names.iter().map(|name| name.as_bytes()).collect()
    }

    /// The name-to-column lookup the indexed resolver reads, built the way the
    /// engine builds it.
    fn lookup_for(record: &ByteRecord) -> HeaderLookup {
        let mut lookup = HeaderLookup::default();
        lookup.rebuild(record);
        lookup
    }

    /// `cNNN` for `0..count`, the same fixed-width names the width benchmarks
    /// use, so a column keeps its name at every width.
    fn column_names(count: usize) -> Vec<&'static str> {
        static NAMES: LazyLock<Vec<String>> = LazyLock::new(|| (0..200).map(|index| format!("c{index:03}")).collect());
        NAMES[..count].iter().map(String::as_str).collect()
    }

    /// Assert the scan and indexed resolvers agree, so a wide typed mapping can
    /// take the indexed path without changing a mapping or an error.
    #[track_caller]
    fn assert_parity(record: &ByteRecord, names: &[&'static str], aliases: FieldAliases) -> Result<Vec<usize>, Error> {
        let lookup = lookup_for(record);
        let scanned = resolve_decode_mapping(record, names, aliases);
        let indexed = resolve_decode_mapping_indexed(record, &lookup, names, aliases);
        match (scanned, indexed) {
            (Ok(scan), Ok(index)) => {
                assert_eq!(scan, index, "scan and indexed mappings differ");
                Ok(scan)
            }
            (Err(scan), Err(index)) => {
                assert_eq!(scan.kind(), index.kind(), "scan and indexed error kinds differ");
                Err(scan)
            }
            (scan, index) => panic!("resolvers disagreed: {scan:?} vs {index:?}"),
        }
    }

    #[test]
    fn identity_and_reordered_wide_mappings_match_the_scan() {
        for width in [64_usize, 100, 200] {
            let record = headers(&column_names(width));

            // Every column in order.
            let identity = column_names(width);
            assert_eq!(
                assert_parity(&record, &identity, &[]).expect("identity resolves"),
                (0..width).collect::<Vec<_>>(),
            );

            // Every column, reversed, so nothing decodes as the identity and
            // every name resolves to a different column than its position.
            let mut reversed = column_names(width);
            reversed.reverse();
            assert_eq!(
                assert_parity(&record, &reversed, &[]).expect("reversed resolves"),
                (0..width).rev().collect::<Vec<_>>(),
            );

            // First and last only, the two-column shape that must still resolve
            // correctly at a width the indexed path handles.
            let ends = [identity[0], identity[width - 1]];
            assert_eq!(assert_parity(&record, &ends, &[]).expect("ends resolve"), vec![0, width - 1],);
        }
    }

    #[test]
    fn missing_and_ambiguous_wide_names_error_like_the_scan() {
        let record = headers(&column_names(100));

        // A name no column carries is a missing-header error on both paths.
        let mut with_missing = column_names(100);
        with_missing[10] = "absent";
        let error = assert_parity(&record, &with_missing, &[]).expect_err("missing name errors");
        assert_eq!(error.kind(), ErrorKind::MissingHeader);

        // A duplicated header makes the name that reaches it ambiguous. Column
        // 50 is renamed to repeat column 49's name, so resolving `c049` finds
        // two columns on both paths.
        let mut dup_names = column_names(100);
        dup_names[50] = "c049";
        let dup_record = headers(&dup_names);
        let names = column_names(100);
        let error = assert_parity(&dup_record, &names, &[]).expect_err("a duplicate header is ambiguous");
        assert_eq!(error.kind(), ErrorKind::DuplicateHeader);
    }

    #[test]
    fn aliases_resolve_and_stay_ambiguous_on_both_paths() {
        static ALIASES: [&[&str]; 80] = {
            let mut aliases: [&[&str]; 80] = [&[]; 80];
            aliases[7] = &["legacy"];
            aliases
        };

        // A name absent from the header but matched by an alias resolves to the
        // aliased column, at a width that uses the indexed path.
        let mut header_names = column_names(80);
        header_names[7] = "legacy";
        let record = headers(&header_names);

        let mut names = column_names(80);
        names[7] = "modern";

        let mapping = assert_parity(&record, &names, &ALIASES).expect("alias resolves");
        assert_eq!(mapping[7], 7);

        // When both the name and its alias are present as distinct columns, the
        // union is two columns and the field is ambiguous on both paths.
        let mut both = header_names.clone();
        both[7] = "modern";
        both.push("legacy");
        let both_record = headers(&both);
        let error = assert_parity(&both_record, &names, &ALIASES).expect_err("name and alias both present");
        assert_eq!(error.kind(), ErrorKind::DuplicateHeader);
    }

    #[test]
    fn a_name_equal_to_its_own_alias_is_not_treated_as_a_second_match() {
        // The indexed path must fold the repeat away rather than count the same
        // column twice and reject a legitimately unique name.
        let record = headers(&["only"]);
        let names: &'static [&'static str] = &["only"];
        let aliases: FieldAliases = &[&["only"]];
        let mapping = assert_parity(&record, names, aliases).expect("self-alias resolves");
        assert_eq!(mapping, vec![0]);
    }

    #[test]
    fn typed_mapping_only_collapses_a_complete_identity() {
        assert_eq!(typed_mapping_from(vec![0, 1, 2], 3), TypedMapping::Identity);
        assert_eq!(typed_mapping_from(vec![0, 2, 1], 3), TypedMapping::Mapped(Arc::from([0, 2, 1])));
        assert_eq!(typed_mapping_from(vec![0, 1], 3), TypedMapping::Mapped(Arc::from([0, 1])));
    }

    #[test]
    fn typed_mapping_debug_reports_only_shape_and_length() {
        assert_eq!(format!("{:?}", TypedMapping::Identity), "Identity");
        assert_eq!(format!("{:?}", TypedMapping::Mapped(Arc::from([4, 2, 9]))), "Mapped(3)");
    }
}
