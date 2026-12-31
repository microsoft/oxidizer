// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use core::hash::{Hash, Hasher};
use core::{any, fmt};

#[cfg(any(test, feature = "multibyte"))]
use crate::config::Tail;
use crate::config::{
    BlankRecords, Dialect, Escape, InitialSpace, Nulls, Quoting, ReadBom, RecordEnding, Recovery, Syntax, Whitespace, WriteBom,
};
use crate::{Error, ErrorKind};

/// Which built-in format a [`FormatOptions`] value came from, if any.
///
/// Comparing every affected field costs more than parser construction. Every
/// built-in already knows which format it is, so carrying that answer along
/// turns recognition into a single match.
///
/// The tag is a hint that can be pessimistic but never optimistic. Any setter
/// drops it to [`FormatTag::Custom`] because a modified built-in is no longer
/// the original format. `Custom` means only "ask the fields", so a value
/// without a tag still classifies accurately on the slower path. The tag is not
/// part of format identity and takes no part in comparing two formats.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum FormatTag {
    Csv,
    Tsv,
    Semicolon,
    Pipe,
    /// Built-in preset without a specialized parser kernel.
    KnownOther,
    /// Assembled by a caller, or a built-in modified after creation.
    Custom,
}

/// A complete description of one CSV format, for both reading and writing.
///
/// A format captures everything that identifies a CSV flavor: its syntax
/// (delimiter, quote, record ending, escape rules, comments) and its reading
/// and writing conventions. It does *not* carry per-invocation concerns such as
/// headers, resource limits, or buffer sizes. Those belong to
/// [`ParseOptions`](super::ParseOptions) and
/// [`EmitOptions`](super::EmitOptions). A format and its invocation
/// configuration are independent, and callers pass both explicitly when
/// building a parser or emitter.
///
/// Some fields primarily affect reading (`trim`, `skip_initial_space`,
/// `syntax`, `read_bom`) and others primarily affect writing (`quoting`,
/// `write_bom`). Both live here because they must describe one coherent format.
/// Construction rejects combinations whose writer output cannot read back under
/// the matching parser configuration. The writer quotes any field whose edge
/// whitespace the parser will strip, or returns an error when the quoting
/// policy forbids quoting.
///
/// Three cases are left to the caller. [`Quoting::Raw`] writes fields unchanged
/// even when that is ambiguous. A [`Whitespace`] policy that also trims quoted
/// fields loses edge whitespace that no writer can protect. BOM policies are
/// also paired by the caller: [`ReadBom::Reject`] rejects an emitted BOM,
/// [`ReadBom::Preserve`] retains it as leading bytes, and [`ReadBom::Detect`]
/// strips an emitted BOM on round-trip.
///
/// Every constructor and setter is `const`, so you can declare custom formats
/// as constants:
///
/// ```
/// use coseva::config::{EmitOptions, FormatOptions, ParseOptions, Whitespace};
///
/// const LOOSE_SEMICOLON: FormatOptions = FormatOptions::SEMICOLON
///     .trim(Whitespace::ALL)
///     .comment(Some(b'#'));
/// ```
///
/// A parser or emitter tests structural bytes at build time, not when you
/// declare a format, because `const` setters cannot report errors.
#[derive(Clone, Copy, Eq)]
#[cfg_attr(any(test, feature = "serde"), derive(::serde::Deserialize))]
#[cfg_attr(any(test, feature = "serde"), serde(try_from = "super::serde::FormatData"))]
pub struct FormatOptions {
    pub(crate) dialect: Dialect,
    pub(crate) trim: Whitespace,
    pub(crate) blank_records: BlankRecords,
    pub(crate) read_bom: ReadBom,
    pub(crate) write_bom: WriteBom,
    pub(crate) syntax: Syntax,
    pub(crate) nulls: Nulls,
    pub(crate) quoting: Quoting,
    pub(crate) skip_initial_space: bool,
    /// Which built-in this came from. A construction-time hint only.
    pub(crate) tag: FormatTag,
}

/// Two formats are equal when they describe the same format.
///
/// Equality excludes the internal built-in tag because that tag records how the
/// value was constructed rather than what it means. A format assembled field by
/// field, such as one restored from an index, must still equal the built-in it
/// describes.
impl PartialEq for FormatOptions {
    #[expect(
        clippy::unneeded_field_pattern,
        reason = "naming every field makes a new one a compile error here rather than a field silently left out of equality"
    )]
    fn eq(&self, other: &Self) -> bool {
        let Self {
            dialect,
            trim,
            blank_records,
            read_bom,
            write_bom,
            syntax,
            nulls,
            quoting,
            skip_initial_space,
            tag: _,
        } = self;

        *dialect == other.dialect
            && *trim == other.trim
            && *blank_records == other.blank_records
            && *read_bom == other.read_bom
            && *write_bom == other.write_bom
            && *syntax == other.syntax
            && *nulls == other.nulls
            && *quoting == other.quoting
            && *skip_initial_space == other.skip_initial_space
    }
}

/// Hashes the same fields that [`PartialEq`] compares, so formats that compare
/// equal hash equally whichever built-in they were spelled from.
impl Hash for FormatOptions {
    #[expect(
        clippy::unneeded_field_pattern,
        reason = "naming every field makes a new one a compile error here rather than a field silently left out of the hash"
    )]
    fn hash<H: Hasher>(&self, state: &mut H) {
        let Self {
            dialect,
            trim,
            blank_records,
            read_bom,
            write_bom,
            syntax,
            nulls,
            quoting,
            skip_initial_space,
            tag: _,
        } = self;

        dialect.hash(state);
        trim.hash(state);
        blank_records.hash(state);
        read_bom.hash(state);
        write_bom.hash(state);
        syntax.hash(state);
        nulls.hash(state);
        quoting.hash(state);
        skip_initial_space.hash(state);
    }
}

/// Prints what the format is.
///
/// Output omits the internal built-in tag because that tag describes how the
/// value was constructed rather than how it parses.
#[expect(
    clippy::missing_fields_in_debug,
    reason = "`tag` is a construction-time hint about how the value was spelled, not part of the format it describes"
)]
impl fmt::Debug for FormatOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = any::type_name::<Self>()
            .rsplit("::")
            .next()
            .expect("rsplit on a string slice always yields at least one segment");
        f.debug_struct(name)
            .field("dialect", &self.dialect)
            .field("trim", &self.trim)
            .field("blank_records", &self.blank_records)
            .field("read_bom", &self.read_bom)
            .field("write_bom", &self.write_bom)
            .field("syntax", &self.syntax)
            .field("nulls", &self.nulls)
            .field("quoting", &self.quoting)
            .field("skip_initial_space", &self.skip_initial_space)
            .finish()
    }
}

impl FormatOptions {
    /// The reason this format is unusable, or `None` when it passes configuration checks.
    ///
    /// This enforces the same rules as
    /// [`crate::stream::adapters::SliceReader::with_options`] in a `const`
    /// form. A format declared with [`crate::csv_format`] fails to compile
    /// instead of failing when a parser is built.
    ///
    /// ```
    /// use coseva::config::FormatOptions;
    ///
    /// assert!(FormatOptions::CSV.invalidity().is_none());
    /// // A delimiter cannot also be the quote byte.
    /// assert!(FormatOptions::CSV.delimiter(b'"').invalidity().is_some());
    /// ```
    #[must_use]
    pub const fn invalidity(self) -> Option<&'static str> {
        if let Some(reason) = self.dialect.invalidity() {
            return Some(reason);
        }
        if self.skip_initial_space
            && (self.dialect.delimiter == b' '
                || self.dialect.record_ending.byte() == b' '
                || (self.syntax.quoting_enabled() && self.dialect.quote == b' ')
                || matches!(self.dialect.escape, Escape::Unquoted(b' ')))
        {
            return Some("skipping initial spaces conflicts with a structural space byte");
        }
        if !matches!(self.read_bom, ReadBom::Preserve)
            && (Self::separator_overlaps_bom(self.dialect.delimiter, self.dialect.delimiter_tail().as_slice())
                || Self::separator_overlaps_bom(self.dialect.record_ending.byte(), self.dialect.ending_tail().as_slice()))
        {
            return Some("a separator that overlaps a UTF-8 byte-order mark requires ReadBom::Preserve");
        }
        if !matches!(self.read_bom, ReadBom::Preserve) && self.syntax.quoting_enabled() && self.dialect.quote == b'\xEF' {
            return Some("an active quote byte of 0xEF requires ReadBom::Preserve");
        }
        if !matches!(self.read_bom, ReadBom::Preserve) && self.unquoted_escape_overlaps_bom() {
            return Some("unquoted escaping that can create a UTF-8 byte-order mark requires ReadBom::Preserve");
        }
        if self.mysql_spelling_conflicts(self.dialect.delimiter)
            || self.mysql_spelling_conflicts(self.dialect.quote)
            || self.mysql_spelling_conflicts(self.dialect.record_ending.byte())
            || matches!(self.dialect.comment, Some(byte) if self.mysql_spelling_conflicts(byte))
        {
            return Some("MySQL escape or NULL spelling conflicts with a structural byte");
        }
        if matches!(self.nulls, Nulls::Mysql) && matches!(self.dialect.escape, Escape::Unquoted(b'N')) {
            return Some("unquoted escape byte conflicts with the MySQL NULL spelling");
        }

        if self.dialect.escape.escapes_unquoted() && !matches!(self.quoting, Quoting::Never) {
            return Some("unquoted escaping requires Quoting::Never");
        }
        if !self.syntax.quoting_enabled() && matches!(self.quoting, Quoting::Necessary | Quoting::Always | Quoting::NonNumeric) {
            return Some("quote-producing output requires parser quote syntax");
        }
        match self.nulls {
            Nulls::PostgresCsv
                if self.dialect.escape.escapes_unquoted()
                    || !self.syntax.quoting_enabled()
                    || matches!(self.quoting, Quoting::Never | Quoting::Raw) =>
            {
                Some("PostgreSQL CSV NULLs require protective quoting")
            }
            Nulls::Mysql
                if matches!(self.quoting, Quoting::Raw)
                    || (matches!(self.quoting, Quoting::Never) && !self.dialect.escape.escapes_unquoted()) =>
            {
                Some("MySQL NULLs require quoting or unquoted escaping")
            }
            Nulls::None | Nulls::PostgresCsv | Nulls::Mysql => self.blank_record_invalidity(),
        }
    }

    const fn separator_overlaps_bom(byte: u8, tail: &[u8]) -> bool {
        match byte {
            0xEF => matches!(tail, [] | [0xBB] | [0xBB, 0xBF, ..]),
            0xBB => matches!(tail, [] | [0xBF, ..]),
            0xBF => true,
            _ => false,
        }
    }

    const fn unquoted_escape_overlaps_bom(self) -> bool {
        let dialect = self.dialect;
        let literal_ef = dialect.delimiter != 0xEF
            && dialect.quote != 0xEF
            && dialect.record_ending.byte() != 0xEF
            && !matches!(dialect.comment, Some(0xEF));
        let escapes_middle = dialect.delimiter == 0xBB || dialect.quote == 0xBB || dialect.record_ending.byte() == 0xBB;
        let escapes_final = dialect.delimiter == 0xBF || dialect.quote == 0xBF || dialect.record_ending.byte() == 0xBF;
        // The escape can supply any BOM byte only if earlier bytes stay literal.
        match dialect.escape {
            Escape::Unquoted(0xEF) => !escapes_final && (escapes_middle || matches!(dialect.comment, Some(0xBB))),
            Escape::Unquoted(0xBB) => literal_ef && escapes_final,
            Escape::Unquoted(0xBF) => literal_ef && !escapes_middle,
            _ => false,
        }
    }

    const fn mysql_spelling_conflicts(self, byte: u8) -> bool {
        (matches!(self.dialect.escape, Escape::Mysql) && matches!(byte, b'0' | b'b' | b'n' | b'r' | b't' | b'Z'))
            || (matches!(self.nulls, Nulls::Mysql) && matches!(byte, b'\\' | b'N'))
    }

    /// Why skipping blank records can discard a record that contains fields.
    ///
    /// Without quoting, such a record writes as a blank line, and so does a
    /// lone `PostgreSQL` CSV NULL. Skipping blank records drops both.
    const fn blank_record_invalidity(self) -> Option<&'static str> {
        if !matches!(self.blank_records, BlankRecords::Skip) {
            None
        } else if self.dialect.delimiter == b'\r'
            && matches!(self.dialect.delimiter_tail().as_slice(), [] | [b'\n', ..])
            && matches!(self.dialect.record_ending, RecordEnding::Newline)
        {
            Some("skipping blank records with a carriage-return delimiter and newline endings can discard two empty fields")
        } else if matches!(self.quoting, Quoting::Never) {
            Some("skipping blank records requires a quoting policy that can write an empty field")
        } else if matches!(self.nulls, Nulls::PostgresCsv) {
            Some("skipping blank records drops a record holding one PostgreSQL CSV NULL")
        } else {
            None
        }
    }

    #[inline]
    pub(crate) fn validate(self) -> Result<(), Error> {
        // #[gamma::skip(cond.always_false, logical.or_remove_left, logical.or_remove_right, logical.or_to_and, reason = "both CSV variants also pass validate_slow; weakening this shortcut only repeats validation")]
        if self == Self::CSV || self == Self::CSV.read_bom(ReadBom::Preserve) {
            return Ok(());
        }
        self.validate_slow()
    }

    #[cold]
    fn validate_slow(self) -> Result<(), Error> {
        match self.invalidity() {
            Some(reason) => Err(Error::detailed(ErrorKind::Configuration, reason)),
            None => Ok(()),
        }
    }

    /// Standard comma-separated values.
    pub const CSV: Self = Self {
        tag: FormatTag::Csv,
        ..Self::with_dialect(Dialect::CSV)
    };
    /// Tab-separated values.
    pub const TSV: Self = Self {
        tag: FormatTag::Tsv,
        ..Self::with_dialect(Dialect::TSV)
    };
    /// Semicolon-separated values.
    pub const SEMICOLON: Self = Self {
        tag: FormatTag::Semicolon,
        ..Self::with_dialect(Dialect::SEMICOLON)
    };
    /// Pipe-delimited values.
    pub const PIPE: Self = Self {
        tag: FormatTag::Pipe,
        ..Self::with_dialect(Dialect::PIPE)
    };
    /// Comma-separated values with backslash escaping.
    pub const BACKSLASH_CSV: Self = Self {
        tag: FormatTag::KnownOther,
        ..Self::with_dialect(Dialect::BACKSLASH_CSV)
    };
    /// Tab-separated values with backslash escaping.
    pub const BACKSLASH_TSV: Self = Self {
        tag: FormatTag::KnownOther,
        ..Self::with_dialect(Dialect::BACKSLASH_TSV)
    };
    /// CSV with `#` comments and skipped physical blank lines.
    pub const COMMENTED_CSV: Self = Self {
        tag: FormatTag::KnownOther,
        blank_records: BlankRecords::Skip,
        ..Self::with_dialect(Dialect::COMMENTED_CSV)
    };
    /// CSV with leading and trailing ASCII whitespace removed from unquoted
    /// fields.
    ///
    /// Quoted fields keep their whitespace, so the writer quotes a value that
    /// starts or ends with ASCII whitespace, and it reads back unchanged.
    pub const TRIMMED_CSV: Self = Self {
        tag: FormatTag::KnownOther,
        trim: Whitespace::ALL.unquoted_only(),
        ..Self::with_dialect(Dialect::CSV)
    };
    /// CSV that ignores spaces immediately following delimiters.
    ///
    /// This matches Python `skipinitialspace=True`: the first field and
    /// trailing spaces are not trimmed. The writer quotes a later field that
    /// starts with a space, so the space reads back as data.
    pub const PYTHON_CSV: Self = Self {
        tag: FormatTag::KnownOther,
        skip_initial_space: true,
        ..Self::with_dialect(Dialect::CSV)
    };
    /// Python `csv` with `quoting=QUOTE_NONE` and `escapechar='\\'`.
    ///
    /// Nothing is quoted. The writer prefixes any delimiter, record terminator,
    /// quote, or backslash inside a field with a backslash. The parser reads
    /// properly escaped records back the same way; a dangling escape byte at
    /// EOF with no following byte is retained literally as Coseva-specific
    /// behavior. See [`Escape::Unquoted`].
    ///
    /// # Performance
    ///
    /// A record without a backslash stays on the vectorized path. A record with
    /// one falls back to the general parser.
    pub const PYTHON_ESCAPED: Self = Self {
        tag: FormatTag::KnownOther,
        syntax: Syntax::Compatible(Recovery::NONE),
        quoting: Quoting::Never,
        ..Self::with_dialect(Dialect::PYTHON_ESCAPED)
    };
    /// Strict RFC 4180 with CRLF separating records; the final input record may end at EOF without a trailing CRLF.
    pub const RFC4180: Self = Self {
        tag: FormatTag::KnownOther,
        read_bom: ReadBom::Reject,
        ..Self::with_dialect(Dialect::RFC4180)
    };
    /// Excel-compatible CRLF records that detect a BOM on read and write one.
    ///
    /// # Security
    ///
    /// The writer quotes and escapes fields as the format requires, but it
    /// does not change their content. It does not neutralize a field that
    /// starts with `=`, `+`, `-`, `@`, a tab, or a carriage return.
    /// Excel and other spreadsheet programs can evaluate such a field as a
    /// formula. This attack is called CSV injection or formula injection.
    ///
    /// When you write untrusted text for spreadsheet users, neutralize the
    /// fields before you emit them. A common mitigation puts a single quote
    /// (`'`) in front of each field that starts with one of these characters.
    /// The prefix also changes legitimate values such as `-5`, so apply it only
    /// to free-text columns.
    ///
    /// ```
    /// use std::borrow::Cow;
    ///
    /// use bytesbuf::mem::GlobalPool;
    /// use coseva::config::{EmitOptions, FormatOptions};
    /// use coseva::stream::adapters::BytesWriter;
    ///
    /// fn neutralize(field: &str) -> Cow<'_, str> {
    ///     if field.starts_with(['=', '+', '-', '@', '\t', '\r']) {
    ///         Cow::Owned(format!("'{field}"))
    ///     } else {
    ///         Cow::Borrowed(field)
    ///     }
    /// }
    ///
    /// let memory = GlobalPool::new();
    /// let mut writer = BytesWriter::with_options(FormatOptions::EXCEL, EmitOptions::new(), &memory)?;
    /// let row = ["Boston", "=SUM(A1:A9)"].map(neutralize);
    /// writer.push(row.iter().map(|field| field.as_bytes()))?;
    /// assert_eq!(writer.finish_vec()?, b"\xEF\xBB\xBFBoston,'=SUM(A1:A9)\r\n");
    /// # Ok::<(), coseva::Error>(())
    /// ```
    pub const EXCEL: Self = Self {
        tag: FormatTag::KnownOther,
        write_bom: WriteBom::Emit,
        ..Self::with_dialect(Dialect::EXCEL)
    };
    /// `PostgreSQL` `COPY ... CSV`, where an unquoted empty field is NULL.
    pub const POSTGRES_COPY_CSV: Self = Self {
        tag: FormatTag::KnownOther,
        nulls: Nulls::PostgresCsv,
        ..Self::with_dialect(Dialect::POSTGRES_COPY_CSV)
    };
    /// `MySQL` text export with unquoted backslash escapes and `\N` NULL fields.
    ///
    /// # Performance
    ///
    /// See [`Escape::Mysql`]. Records with a backslash leave the vectorized
    /// path. Records without one stay on it.
    pub const MYSQL: Self = Self {
        tag: FormatTag::KnownOther,
        syntax: Syntax::Compatible(Recovery::NONE),
        nulls: Nulls::Mysql,
        quoting: Quoting::Never,
        ..Self::with_dialect(Dialect::MYSQL)
    };

    /// Construct the default CSV format.
    ///
    /// This is equivalent to [`FormatOptions::CSV`]: a comma delimiter, double
    /// quotes, LF record endings, no comment byte, no trimming, and no NULL
    /// convention.
    ///
    /// ```
    /// use coseva::config::FormatOptions;
    ///
    /// assert_eq!(FormatOptions::new(), FormatOptions::CSV);
    /// ```
    #[must_use]
    #[inline]
    pub const fn new() -> Self {
        Self::CSV
    }

    const fn with_dialect(dialect: Dialect) -> Self {
        Self {
            dialect,
            trim: Whitespace::NONE,
            blank_records: BlankRecords::Preserve,
            read_bom: ReadBom::Detect,
            write_bom: WriteBom::Omit,
            syntax: Syntax::Strict,
            nulls: Nulls::None,
            quoting: Quoting::Necessary,
            skip_initial_space: false,
            tag: FormatTag::Custom,
        }
    }

    /// Set the field delimiter.
    #[must_use]
    #[inline]
    pub const fn delimiter(mut self, delimiter: u8) -> Self {
        self.tag = FormatTag::Custom;
        self.dialect.delimiter = delimiter;
        #[cfg(any(test, feature = "multibyte"))]
        {
            self.dialect.delimiter_tail = Tail::EMPTY;
        };
        self
    }

    /// Set a field delimiter of more than one byte.
    ///
    /// Files delimited by `||` or `\t|\t` exist, and pandas `read_csv` accepts
    /// a multi-character separator. A one-byte sequence matches
    /// [`delimiter`](Self::delimiter). The sequence can be up to four bytes. A
    /// parser or emitter reports an empty or longer sequence at build time.
    ///
    /// # Performance
    ///
    /// A multi-byte separator leaves the vectorized path, because every scan in
    /// the crate matches single bytes. It costs the dialects that do not use one
    /// nothing at all: the fast path is chosen by a test that is constant for
    /// them.
    ///
    /// ```
    /// use coseva::config::{FormatOptions, Headers, ParseOptions};
    /// use coseva::stream::adapters::SliceReader;
    ///
    /// let format = FormatOptions::CSV.delimiter_sequence(b"||");
    /// let options = ParseOptions::new().headers(Headers::None);
    /// let mut reader = SliceReader::with_options(b"a|b||c\n", format, options)?;
    /// let mut line = reader
    ///     .next_line()?
    ///     .ok_or_else(|| std::io::Error::other("expected one record"))?;
    /// let record = line.record()?;
    /// assert_eq!(record.get(0), Some(&b"a|b"[..]));
    /// assert_eq!(record.get(1), Some(&b"c"[..]));
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    #[must_use]
    #[cfg(any(test, feature = "multibyte"))]
    pub const fn delimiter_sequence(mut self, delimiter: &[u8]) -> Self {
        self.tag = FormatTag::Custom;
        if !delimiter.is_empty() {
            self.dialect.delimiter = delimiter[0];
        }
        self.dialect.delimiter_tail = Tail::of(delimiter);
        self
    }

    /// Set the quote byte.
    #[must_use]
    #[inline]
    pub const fn quote(mut self, quote: u8) -> Self {
        self.tag = FormatTag::Custom;
        self.dialect.quote = quote;
        self
    }

    /// Set the record terminator.
    #[must_use]
    #[inline]
    pub const fn record_ending(mut self, record_ending: RecordEnding) -> Self {
        self.tag = FormatTag::Custom;
        self.dialect.record_ending = record_ending;
        #[cfg(any(test, feature = "multibyte"))]
        {
            self.dialect.ending_tail = Tail::EMPTY;
        };
        self
    }

    /// Set a record terminator of more than one byte.
    ///
    /// Same shape and cost as [`delimiter_sequence`](Self::delimiter_sequence).
    /// The sequence can be up to four bytes, leaves the vectorized path, and
    /// fails at parser or emitter build time if invalid. A one-byte sequence
    /// matches [`RecordEnding::Byte`].
    ///
    /// ```
    /// use coseva::config::{FormatOptions, Headers, ParseOptions};
    /// use coseva::stream::adapters::SliceReader;
    ///
    /// let format = FormatOptions::CSV.record_ending_sequence(b"@@");
    /// let options = ParseOptions::new().headers(Headers::None);
    /// let mut reader = SliceReader::with_options(b"a,b@@c,d@@", format, options)?;
    /// let mut line = reader
    ///     .next_line()?
    ///     .ok_or_else(|| std::io::Error::other("expected one record"))?;
    /// assert_eq!(line.record()?.get(1), Some(&b"b"[..]));
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    #[must_use]
    #[cfg(any(test, feature = "multibyte"))]
    pub const fn record_ending_sequence(mut self, record_ending: &[u8]) -> Self {
        self.tag = FormatTag::Custom;
        if !record_ending.is_empty() {
            self.dialect.record_ending = RecordEnding::Byte(record_ending[0]);
        }
        self.dialect.ending_tail = Tail::of(record_ending);
        self
    }

    /// Set the field escaping policy. See [`Escape`].
    #[must_use]
    #[inline]
    pub const fn escape(mut self, escape: Escape) -> Self {
        self.tag = FormatTag::Custom;
        self.dialect.escape = escape;
        self
    }

    /// Recognize comments beginning with this byte.
    #[must_use]
    #[inline]
    pub const fn comment(mut self, comment: Option<u8>) -> Self {
        self.tag = FormatTag::Custom;
        self.dialect.comment = comment;
        self
    }

    /// Configure ASCII-whitespace trimming.
    ///
    /// When `trim` leaves quoted fields alone, the writer quotes a field that
    /// starts or ends with ASCII whitespace, so it reads back unchanged. Under
    /// [`Quoting::Never`] such a field is an encoding error instead. A policy
    /// that trims quoted fields too strips that whitespace whatever the writer
    /// does.
    #[must_use]
    #[inline]
    pub const fn trim(mut self, trim: Whitespace) -> Self {
        self.tag = FormatTag::Custom;
        self.trim = trim;
        self
    }

    /// Configure physical blank-line handling.
    ///
    /// [`BlankRecords::Skip`] cannot be combined with [`Quoting::Never`] or
    /// [`Nulls::PostgresCsv`]. Both write a record with one empty field, or one
    /// NULL, as a blank line that the parser then drops.
    #[must_use]
    #[inline]
    pub const fn blank_records(mut self, blank_records: BlankRecords) -> Self {
        self.tag = FormatTag::Custom;
        self.blank_records = blank_records;
        self
    }

    /// Configure leading UTF-8 BOM handling on read.
    ///
    /// Delimiters and record endings that overlap a leading UTF-8 BOM require [`ReadBom::Preserve`].
    /// An active quote byte of `0xEF` also requires this policy.
    /// Unquoted escaping also requires it when escaping a byte can create a leading BOM.
    #[must_use]
    #[inline]
    pub const fn read_bom(mut self, read_bom: ReadBom) -> Self {
        self.tag = FormatTag::Custom;
        self.read_bom = read_bom;
        self
    }

    /// Whether a UTF-8 BOM is written at the start of the document.
    #[must_use]
    #[inline]
    pub const fn emits_bom(self) -> bool {
        matches!(self.write_bom, WriteBom::Emit)
    }

    /// Configure UTF-8 BOM output on write.
    #[must_use]
    #[inline]
    pub const fn write_bom(mut self, write_bom: WriteBom) -> Self {
        self.tag = FormatTag::Custom;
        self.write_bom = write_bom;
        self
    }

    /// Configure strict parsing or explicit compatibility recovery.
    #[must_use]
    #[inline]
    pub const fn syntax(mut self, syntax: Syntax) -> Self {
        self.tag = FormatTag::Custom;
        self.syntax = syntax;
        self
    }

    /// Configure explicit database NULL recognition and encoding.
    #[must_use]
    #[inline]
    pub const fn nulls(mut self, nulls: Nulls) -> Self {
        self.tag = FormatTag::Custom;
        self.nulls = nulls;
        self
    }

    /// Configure when the emitter quotes a field.
    #[must_use]
    #[inline]
    pub const fn quoting(mut self, quoting: Quoting) -> Self {
        self.tag = FormatTag::Custom;
        self.quoting = quoting;
        self
    }

    /// Ignore spaces immediately following field delimiters.
    ///
    /// This does not trim the first field or trailing spaces. The writer
    /// quotes a field after the first that starts with a space, or under
    /// [`Quoting::Never`] reports an encoding error for it.
    ///
    /// Readers and writers reject [`InitialSpace::Skip`]
    /// when a delimiter or record ending starts with a space. With that policy,
    /// the unquoted escape byte must not be a space. If quote syntax is enabled,
    /// the quote byte must not be a space. The parser can otherwise discard
    /// these bytes as spaces after a delimiter.
    #[must_use]
    #[inline]
    pub const fn initial_space(mut self, policy: InitialSpace) -> Self {
        self.tag = FormatTag::Custom;
        self.skip_initial_space = matches!(policy, InitialSpace::Skip);
        self
    }

    #[cfg(any(test, feature = "index"))]
    pub(crate) const fn from_dialect(dialect: Dialect) -> Self {
        Self::with_dialect(dialect)
    }
}

impl Default for FormatOptions {
    fn default() -> Self {
        Self::CSV
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

    fn hash_input(format: &FormatOptions) -> Vec<Vec<u8>> {
        let mut state = RecordingHasher::default();
        format.hash(&mut state);
        state.0
    }

    #[test]
    fn hashing_includes_each_behavioral_format_choice() {
        let base = FormatOptions::CSV;
        let variants = [
            base.trim(Whitespace::ALL),
            base.blank_records(BlankRecords::Skip),
            base.read_bom(ReadBom::Reject),
            base.write_bom(WriteBom::Emit),
            base.syntax(Syntax::Compatible(Recovery::NONE)),
            base.nulls(Nulls::Mysql),
            base.quoting(Quoting::Always),
            FormatOptions {
                skip_initial_space: true,
                ..base
            },
        ];
        for variant in variants {
            assert_ne!(hash_input(&base), hash_input(&variant), "{variant:?}");
        }
    }

    #[test]
    fn mysql_escape_codes_cannot_also_name_structural_bytes() {
        let mysql = FormatOptions::MYSQL;
        for invalid in [
            mysql.delimiter(b'0'),
            mysql.quote(b'b'),
            mysql.record_ending(RecordEnding::Byte(b'n')),
            mysql.comment(Some(b'r')),
            mysql.delimiter(b't'),
            mysql.delimiter(b'Z'),
            mysql.delimiter(b'N'),
        ] {
            assert!(invalid.validate().is_err(), "{invalid:?}");
        }
        mysql
            .delimiter(b'N')
            .nulls(Nulls::None)
            .validate()
            .expect("N is not a NULL spelling here");
        mysql.validate().expect("the MySQL preset is valid");
    }

    #[test]
    fn equality_observes_every_behavioral_field_but_not_the_spelling_hint() {
        let base = FormatOptions::CSV;
        let variants = [
            FormatOptions {
                dialect: Dialect::TSV,
                ..base
            },
            FormatOptions {
                trim: Whitespace::ALL,
                ..base
            },
            FormatOptions {
                blank_records: BlankRecords::Skip,
                ..base
            },
            FormatOptions {
                read_bom: ReadBom::Reject,
                ..base
            },
            FormatOptions {
                write_bom: WriteBom::Emit,
                ..base
            },
            FormatOptions {
                syntax: Syntax::Compatible(Recovery::NONE),
                ..base
            },
            FormatOptions {
                nulls: Nulls::Mysql,
                ..base
            },
            FormatOptions {
                quoting: Quoting::Always,
                ..base
            },
            FormatOptions {
                skip_initial_space: !base.skip_initial_space,
                ..base
            },
        ];
        for changed in variants {
            assert_ne!(base, changed, "{changed:?}");
        }

        assert_eq!(
            base,
            FormatOptions {
                tag: FormatTag::Custom,
                ..base
            }
        );
    }

    #[test]
    fn equal_formats_hash_equally_whatever_their_spelling_hint() {
        let builtin = FormatOptions::CSV;
        let rebuilt = FormatOptions::new().delimiter(b',').quote(b'"');
        assert_ne!(builtin.tag, rebuilt.tag);
        assert_eq!(builtin, rebuilt);
        assert_eq!(hash_input(&builtin), hash_input(&rebuilt));
        assert_ne!(hash_input(&builtin), hash_input(&FormatOptions::TSV));
    }

    #[test]
    fn compatibility_validation_covers_quoting_syntax_escapes_comments_and_nulls() {
        let syntaxes = [Syntax::Strict, Syntax::Compatible(Recovery::NONE)];
        let quoting_modes = [
            Quoting::Necessary,
            Quoting::Always,
            Quoting::Never,
            Quoting::NonNumeric,
            Quoting::Raw,
        ];
        let escapes = [Escape::DoubleQuote, Escape::Backslash(b'!'), Escape::Mysql, Escape::Unquoted(b'!')];
        for syntax in syntaxes {
            for quoting in quoting_modes {
                for escape in escapes {
                    for comment in [None, Some(b'#')] {
                        for read_bom in [ReadBom::Detect, ReadBom::Preserve, ReadBom::Reject] {
                            for write_bom in [WriteBom::Omit, WriteBom::Emit] {
                                for nulls in [Nulls::None, Nulls::PostgresCsv, Nulls::Mysql] {
                                    let format = FormatOptions::CSV
                                        .syntax(syntax)
                                        .quoting(quoting)
                                        .escape(escape)
                                        .comment(comment)
                                        .read_bom(read_bom)
                                        .write_bom(write_bom)
                                        .nulls(nulls);
                                    let unquoted_escape = escape.escapes_unquoted();
                                    let quote_syntax = syntax.quoting_enabled();
                                    let quote_producing = matches!(quoting, Quoting::Necessary | Quoting::Always | Quoting::NonNumeric);
                                    let incompatible = (unquoted_escape && !matches!(quoting, Quoting::Never))
                                        || (!quote_syntax && quote_producing)
                                        || (matches!(nulls, Nulls::PostgresCsv)
                                            && (unquoted_escape || !quote_syntax || matches!(quoting, Quoting::Never | Quoting::Raw)))
                                        || (matches!(nulls, Nulls::Mysql)
                                            && (matches!(quoting, Quoting::Raw)
                                                || (matches!(quoting, Quoting::Never) && !unquoted_escape)));
                                    assert_eq!(format.invalidity().is_some(), incompatible, "{format:?}");
                                }
                            }
                        }
                    }
                }
            }
        }

        assert!(FormatOptions::PYTHON_ESCAPED.comment(Some(b'\\')).invalidity().is_some());
    }
}
