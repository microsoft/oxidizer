// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::borrow::Cow;
use std::fmt;

/// One SQL result column.
///
/// Names need not be unique. Use the column's position to index a result row.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Column {
    name: Cow<'static, str>,
}

impl Column {
    /// Creates a column with a borrowed static name or an owned name.
    ///
    /// A string literal does not allocate. Pass a [`String`] for a dynamic name.
    #[must_use]
    pub fn new(name: impl Into<Cow<'static, str>>) -> Self {
        Self { name: name.into() }
    }

    /// Returns the name reported by the query.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }
}

/// A query parameter or an owned scalar result.
///
/// SQL integers widen to the matching signed or unsigned variant without loss.
/// SQL floating-point values widen to `F64`. Other SQL types require an explicit
/// cast to a supported type.
///
/// Display output omits numeric type suffixes, quotes and escapes text, and writes
/// bytes in hexadecimal. This diagnostic output is not a storage format.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum Value {
    /// A SQL null.
    Null,
    /// A boolean.
    Bool(bool),
    /// A signed integer with at most 64 bits.
    I64(i64),
    /// An unsigned integer with at most 64 bits.
    U64(u64),
    /// A signed 128-bit integer.
    I128(i128),
    /// An unsigned 128-bit integer.
    U128(u128),
    /// A floating-point value.
    F64(f64),
    /// UTF-8 text.
    Text(String),
    /// Binary data.
    Bytes(Vec<u8>),
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Null => f.write_str("NULL"),
            Self::Bool(value) => write!(f, "{value}"),
            Self::I64(value) => write!(f, "{value}"),
            Self::U64(value) => write!(f, "{value}"),
            Self::I128(value) => write!(f, "{value}"),
            Self::U128(value) => write!(f, "{value}"),
            Self::F64(value) => write!(f, "{value:?}"),
            Self::Text(value) => write!(f, "{value:?}"),
            Self::Bytes(value) => {
                f.write_str("0x")?;
                for byte in value {
                    write!(f, "{byte:02x}")?;
                }
                Ok(())
            }
        }
    }
}

/// Query columns and owned rows in matching positional order.
///
/// Results are fully stored in memory. Filter or aggregate large inputs in SQL,
/// or use `LIMIT`. Row order is unspecified without `ORDER BY`.
/// Display output contains quoted column names followed by one row per line.
#[derive(Clone, Debug, PartialEq)]
pub struct QueryResult {
    pub(crate) columns: Vec<Column>,
    pub(crate) rows: Vec<Vec<Value>>,
}

impl QueryResult {
    /// Returns the columns, including for a result with no rows.
    #[must_use]
    pub fn columns(&self) -> &[Column] {
        &self.columns
    }

    /// Returns rows whose cells match the column order.
    #[must_use]
    pub fn rows(&self) -> &[Vec<Value>] {
        &self.rows
    }
}

impl fmt::Display for QueryResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[")?;
        for (index, column) in self.columns.iter().enumerate() {
            if index != 0 {
                f.write_str(", ")?;
            }
            write!(f, "{:?}", column.name())?;
        }
        f.write_str("]")?;
        for row in &self.rows {
            f.write_str("\n[")?;
            for (index, value) in row.iter().enumerate() {
                if index != 0 {
                    f.write_str(", ")?;
                }
                write!(f, "{value}")?;
            }
            f.write_str("]")?;
        }
        Ok(())
    }
}
