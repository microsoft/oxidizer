// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::path::Path;

use duckdb::{AccessMode, Config, Connection};

use crate::{Database, Error};

const SCHEMA_VERSION: u32 = 12;
const FORMAT: &str = "seismograph_sql";
const TABLES: [&str; 12] = [
    "snapshot",
    "recording_policies",
    "threads",
    "allocations",
    "runtime",
    "io",
    "cache",
    "general",
    "frames",
    "symbols",
    "sources",
    "enum_values",
];

fn configuration() -> Result<Config, Error> {
    Config::default()
        .enable_external_access(false)
        .and_then(|config| config.enable_autoload_extension(false))
        .map_err(|source| Error::caused("failed to configure embedded database", source))
}

pub(crate) fn in_memory() -> Result<Database, Error> {
    let mut connection = Connection::open_in_memory_with_flags(configuration()?)
        .map_err(|source| Error::caused("failed to open in-memory database", source))?;
    initialize(&mut connection)?;
    connection.execute_batch("SET lock_configuration = true").map_err(Error::database)?;
    Ok(Database { connection })
}

pub(crate) fn open(path: &Path) -> Result<Database, Error> {
    let config = configuration()?.access_mode(AccessMode::ReadOnly).map_err(Error::database)?;
    let connection = Connection::open_with_flags(path, config)
        .map_err(|source| Error::caused(format!("failed to open database {}", path.display()), source))?;
    validate(&connection)?;
    connection.execute_batch("SET lock_configuration = true").map_err(Error::database)?;
    Ok(Database { connection })
}

pub(crate) fn save(source: &Connection, path: &Path) -> Result<(), Error> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => {
            return Err(Error::caused(
                "database save destination already exists",
                std::io::Error::from(std::io::ErrorKind::AlreadyExists),
            ));
        }
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => {}
        Err(source) => return Err(Error::caused("failed to inspect database save destination", source)),
    }
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let directory = tempfile::tempdir_in(parent).map_err(|source| Error::caused("failed to create database save directory", source))?;
    let temporary = directory.path().join("snapshot.duckdb");
    let mut destination = Connection::open_with_flags(&temporary, configuration()?).map_err(Error::database)?;
    initialize(&mut destination)?;
    transaction(&mut destination, |destination| {
        for table in TABLES {
            let mut statement = source.prepare(&format!("SELECT * FROM {table}")).map_err(Error::database)?;
            let batches = statement.stream_arrow([]).map_err(Error::database)?;
            let mut appender = destination.appender(table).map_err(Error::database)?;
            for batch in batches {
                appender
                    .append_record_batch(batch.map_err(Error::database)?)
                    .map_err(Error::database)?;
            }
            appender
                .flush()
                .map_err(|source| Error::caused(format!("failed to flush saved {table}"), source))?;
        }
        destination
            .execute_batch(include_str!("indexes.sql"))
            .map_err(|source| Error::caused("failed to save query indexes", source))
    })?;
    validate(&destination)?;
    destination
        .execute_batch("CHECKPOINT")
        .map_err(|source| Error::caused("failed to checkpoint saved database", source))?;
    destination
        .close()
        .map_err(|(_, source)| Error::caused("failed to close saved database", source))?;
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&temporary)
        .and_then(|file| file.sync_all())
        .map_err(|source| Error::caused("failed to synchronize saved database", source))?;
    tempfile::TempPath::try_from_path(temporary)
        .map_err(|source| Error::caused("failed to prepare saved database publication", source))?
        .persist_noclobber(path)
        .map_err(|source| Error::caused("failed to publish saved database", source))?;
    Ok(())
}

fn validate(connection: &Connection) -> Result<(), Error> {
    let valid: bool = match connection.query_row(
        "SELECT count(*) = 1
                AND count(*) FILTER (WHERE format = ? AND schema_version = ?) = 1
             FROM __seismograph_sql",
        duckdb::params![FORMAT, SCHEMA_VERSION],
        |row| row.get(0),
    ) {
        Ok(valid) => valid,
        Err(_source) if is_legacy_database(connection)? => {
            return Err(Error::incompatible_database(
                "unsupported Seismograph SQL database format or schema version",
            ));
        }
        Err(source) => return Err(Error::caused("database is not a Seismograph SQL database", source)),
    };
    if !valid {
        return Err(Error::incompatible_database(
            "unsupported Seismograph SQL database format or schema version",
        ));
    }

    fn is_legacy_database(connection: &Connection) -> Result<bool, Error> {
        match connection.query_row(
            "SELECT count(*) = 1
                AND count(*) FILTER (WHERE format = 'seismograph_model') = 1
             FROM __seismograph_model",
            [],
            |row| row.get(0),
        ) {
            Ok(legacy) => Ok(legacy),
            Err(duckdb::Error::DuckDBFailure(_, _)) => Ok(false),
            Err(source) => Err(Error::caused("failed to inspect legacy database metadata", source)),
        }
    }
    let reference = in_memory()?;
    if columns(connection)? != columns(&reference.connection)? {
        return Err(Error::incompatible_database("incomplete or incompatible Seismograph SQL schema"));
    }
    let complete: bool = connection
        .query_row(
            "SELECT (SELECT count(*) FROM snapshot) = 1
                AND (SELECT count(*) FROM recording_policies) = 6
                AND (SELECT count(*) FROM duckdb_tables()
                     WHERE database_name = current_database() AND schema_name = 'main') = 13
                AND (SELECT count(*) FROM duckdb_indexes()
                     WHERE database_name = current_database() AND schema_name = 'main') = 6
                AND (SELECT count(*) FROM duckdb_indexes()
                     WHERE database_name = current_database() AND schema_name = 'main'
                       AND NOT is_unique AND NOT is_primary
                       AND ((table_name IN ('allocations', 'runtime', 'io', 'cache', 'general')
                             AND index_name = table_name || '_thread_id' AND expressions = '[thread_id]')
                         OR (table_name = 'runtime' AND index_name = 'runtime_worker_id' AND expressions = '[worker_id]'))) = 6",
            [],
            |row| row.get(0),
        )
        .map_err(|source| Error::caused("failed to inspect database completeness", source))?;
    if !complete {
        return Err(Error::incompatible_database("incomplete Seismograph SQL database"));
    }
    Ok(())
}

fn columns(connection: &Connection) -> Result<Vec<(String, String, String, String)>, Error> {
    let mut statement = connection
        .prepare(
            "SELECT table_name, column_name, data_type, is_nullable
             FROM information_schema.columns
             WHERE table_catalog = current_database() AND table_schema = 'main'
             ORDER BY table_name, ordinal_position",
        )
        .map_err(Error::database)?;
    statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))
        .map_err(Error::database)?
        .collect::<Result<_, _>>()
        .map_err(Error::database)
}

fn initialize(connection: &mut Connection) -> Result<(), Error> {
    transaction(connection, |connection| {
        connection
            .execute_batch(include_str!("schema.sql"))
            .map_err(|source| Error::caused("failed to create database tables", source))?;
        connection
            .execute_batch(
                "CREATE TABLE __seismograph_sql (
                    format VARCHAR NOT NULL,
                    schema_version UINTEGER NOT NULL
                 )",
            )
            .map_err(|source| Error::caused("failed to create database metadata", source))?;
        connection
            .execute(
                "INSERT INTO __seismograph_sql VALUES (?, ?)",
                duckdb::params![FORMAT, SCHEMA_VERSION],
            )
            .map_err(|source| Error::caused("failed to write database metadata", source))?;
        Ok(())
    })
}

pub(crate) fn transaction<T>(connection: &mut Connection, action: impl FnOnce(&Connection) -> Result<T, Error>) -> Result<T, Error> {
    let transaction = connection
        .transaction()
        .map_err(|source| Error::caused("failed to begin database transaction", source))?;
    match action(&transaction) {
        Ok(value) => {
            transaction
                .commit()
                .map_err(|source| Error::caused("failed to commit database transaction", source))?;
            Ok(value)
        }
        Err(error) => {
            transaction
                .rollback()
                .map_err(|source| Error::caused(format!("{error}; failed to roll back database transaction"), source))?;
            Err(error)
        }
    }
}
