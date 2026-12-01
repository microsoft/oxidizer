// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![forbid(unsafe_code)]
#![cfg_attr(coverage_nightly, feature(coverage_attribute))]

//! Read-only SQL access to raw data from one Seismograph snapshot.
//!
//! [`Database::from_model`] projects the retained capture in a
//! [`seismograph_model::Model`] into an in-memory DuckDB database. The adapter
//! copies raw capture data. It does not reconstruct task lifecycles, pair I/O
//! operations, calculate statistics, or run hotspot analysis.
//!
//! [`Database::save`] writes the database to a new file. [`Database::open`]
//! opens a saved database without loading the source snapshot. Saved databases
//! use a versioned schema. This crate rejects older and incomplete schemas.
//!
//! # Example
//!
//! ```no_run
//! use seismograph_sql::{Database, Value};
//!
//! let bytes = std::fs::read("capture.seismograph")?;
//! let snapshot = seismograph::snapshot::decode(&bytes)?;
//! let model = seismograph_model::Model::from_snapshot(snapshot)?;
//! let database = Database::from_model(&model)?;
//! let result = database.query(
//!     "SELECT event_index, kind FROM general
//!      WHERE thread_id = ? ORDER BY event_index LIMIT 25",
//!     &[Value::U64(7)],
//! )?;
//! println!("{result}");
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! # Query contract
//!
//! [`Database::query`] runs exactly one read-only `SELECT` statement. This
//! includes a statement that starts with `WITH`. Bind data values with `?`
//! parameters. Parameters cannot replace table or column names.
//!
//! Results own their rows. The database does not add a row limit. Use filters,
//! aggregation, and `LIMIT` to control memory use. Use `ORDER BY` when row order
//! matters.
//!
//! The query API disables external file access and automatic extension loading.
//! It also locks the DuckDB configuration. These controls do not make hostile
//! SQL or database files safe.
//!
//! # Raw schema
//!
//! Schema version 12 contains these public tables:
//!
//! | Table | Data |
//! | --- | --- |
//! | `snapshot` | Capture duration, clock, and event counters. |
//! | `recording_policies` | The six source recording policies. |
//! | `threads` | Raw thread-log records in source order. |
//! | `allocations` | Allocation, deallocation, and reallocation events. |
//! | `runtime` | Runtime events. |
//! | `io` | I/O events. |
//! | `cache` | Cache events. |
//! | `general` | General and Arc-dereference events. |
//! | `frames` | Ordered addresses for each distinct nonempty stack. |
//! | `symbols` | Raw symbol records. |
//! | `sources` | Raw source sections, including opaque bytes. |
//! | `enum_values` | Names and captions for numeric enum codes. |
//!
//! Each event belongs to one physical event table. There is no shared `events`
//! table. `event_index` is the event position in the complete source snapshot.
//! Event tables retain source sequence numbers, timestamp ticks, payload fields,
//! nullable values, and all 64 bits of IDs and counters.
//!
//! The `frames` table retains frame order and recursive addresses. Events that
//! share the same captured stack share one `stack_id`. Join `frames` to
//! `symbols` with a left join because symbols can be absent or repeated.
//!
//! The `sources.data` column retains opaque source bytes without decoding them.
//! The adapter reads only the lossless capture held by `seismograph_model`.
//!
//! Six non-unique indexes support ad hoc filters. Each event table has an index
//! on `thread_id`. The `runtime` table also has an index on `worker_id`.
//!
//! # Schema discovery
//!
//! Query `information_schema.columns`, `duckdb_tables()`, and
//! `duckdb_indexes()` to inspect the live schema. `SHOW`, `DESCRIBE`, `PRAGMA`,
//! and `EXPLAIN` are not accepted because the public query API accepts only
//! `SELECT`.
//!
//! ```sql
//! SELECT table_name, column_name, data_type, is_nullable
//! FROM information_schema.columns
//! WHERE table_catalog = current_database() AND table_schema = 'main'
//! ORDER BY table_name, ordinal_position
//! ```

mod enums;
mod error;
mod ingest;
mod names;
mod query;
mod storage;
mod value;

use std::fmt;
use std::path::Path;

pub use error::Error;
pub use seismograph_model::EnumExt;
pub use value::{Column, QueryResult, Value};

/// A synchronous embedded database for one raw Seismograph capture.
///
/// The native DuckDB connection remains private. Query methods return owned
/// Rust values and expose no native handles.
pub struct Database {
    connection: duckdb::Connection,
}

impl Database {
    /// Projects the retained capture from one pure model into a database.
    ///
    /// The method borrows the model and does not clone the decoded snapshot.
    /// Repeated source records and event positions remain unchanged.
    ///
    /// # Errors
    ///
    /// Returns an error if database initialization, value conversion, or a
    /// database write fails.
    pub fn from_model(source: &seismograph_model::Model) -> Result<Self, Error> {
        let mut database = storage::in_memory()?;
        ingest::model(&mut database.connection, source)?;
        Ok(database)
    }

    /// Opens a saved database in read-only mode.
    ///
    /// This method does not load a raw snapshot or rebuild indexes.
    ///
    /// # Errors
    ///
    /// Returns an error for file access failures, unrelated files, corrupt
    /// databases, unsupported schema versions, incomplete schemas, or invalid
    /// indexes.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, Error> {
        storage::open(path.as_ref())
    }

    /// Saves the database to a new file.
    ///
    /// The method never overwrites an existing destination. The in-memory
    /// database remains usable after success or failure.
    ///
    /// # Errors
    ///
    /// Returns an error if the destination exists, its parent is missing, or
    /// copying, synchronization, or publication fails.
    pub fn save(&self, path: impl AsRef<Path>) -> Result<(), Error> {
        storage::save(&self.connection, path.as_ref())
    }

    /// Runs one parameterized read-only SQL `SELECT` statement.
    ///
    /// Results are fully stored in memory. Rows have no defined order unless
    /// the statement includes `ORDER BY`.
    ///
    /// # Errors
    ///
    /// Returns an error for invalid or disallowed SQL, parameter mismatches,
    /// unsupported result types, or query failures.
    pub fn query(&self, sql: &str, params: &[Value]) -> Result<QueryResult, Error> {
        query::execute(&self.connection, sql, params)
    }
}

impl fmt::Debug for Database {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("Database").finish_non_exhaustive()
    }
}
