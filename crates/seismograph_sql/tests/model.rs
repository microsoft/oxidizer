// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Raw projection, query, save, and open behavior through the public API.

#[cfg(test)]
mod support;

use std::error::Error as _;

use seismograph_sql::{Database, Value};

fn database() -> Database {
    Database::from_model(&support::model()).unwrap()
}

#[test]
fn projects_raw_capture_without_narrowing_or_derived_tables() {
    let database = database();
    assert_eq!(
        database
            .query(
                "SELECT capture_duration_nanos, clock, ticks_per_second,
                        total_events, lost_events FROM snapshot",
                &[],
            )
            .unwrap()
            .rows(),
        &[vec![
            Value::U64(u64::MAX),
            Value::U64(1),
            Value::U64(1_000_000_000),
            Value::U64(13),
            Value::U64(5),
        ]]
    );
    assert_eq!(
        database
            .query(
                "SELECT v.name, p.enabled, p.capture_backtraces, p.event_sampling
                 FROM recording_policies p
                 JOIN enum_values v ON v.family = 'class' AND v.code = p.class
                 ORDER BY p.class",
                &[],
            )
            .unwrap()
            .rows(),
        &[
            vec![
                Value::Text("allocation".into()),
                Value::Bool(true),
                Value::Bool(true),
                Value::U64(7),
            ],
            vec![Value::Text("general".into()), Value::Bool(true), Value::Bool(false), Value::U64(3)],
            vec![
                Value::Text("arc_dereference".into()),
                Value::Bool(false),
                Value::Bool(false),
                Value::U64(1),
            ],
            vec![
                Value::Text("runtime_task".into()),
                Value::Bool(false),
                Value::Bool(false),
                Value::U64(1),
            ],
            vec![Value::Text("io".into()), Value::Bool(false), Value::Bool(false), Value::U64(1)],
            vec![Value::Text("cache".into()), Value::Bool(false), Value::Bool(false), Value::U64(1),],
        ]
    );
    assert_eq!(
        database
            .query(
                "SELECT allocation_id, allocation_event_thread_id, heap_id, heap_kind,
                        freed_after_heap_release, address, size_bytes, alignment_bytes
                 FROM allocations WHERE kind = 15",
                &[],
            )
            .unwrap()
            .rows(),
        &[vec![
            Value::U64(11),
            Value::U64(12),
            Value::U64(13),
            Value::U64(2),
            Value::Bool(true),
            Value::U64(u64::MAX),
            Value::U64(u64::MAX - 1),
            Value::U64(16),
        ]]
    );
    assert_eq!(
        database
            .query(
                "SELECT runtime_id, worker_id, subject_id, related_id,
                        runtime_value_0, runtime_value_1
                 FROM runtime ORDER BY event_index",
                &[],
            )
            .unwrap()
            .rows(),
        &[
            vec![
                Value::U64(31),
                Value::U64(32),
                Value::U64(33),
                Value::U64(34),
                Value::U64(35),
                Value::U64(u64::MAX),
            ],
            vec![
                Value::U64(31),
                Value::Null,
                Value::U64(33),
                Value::U64(0),
                Value::U64(0),
                Value::U64(0),
            ],
        ]
    );
    assert_eq!(
        database
            .query(
                "SELECT io_operation_id, io_resource_id, io_buffer_id,
                        io_requested_bytes, io_completed_bytes, io_buffer_len,
                        io_buffer_span_count, io_resource_kind, io_outcome
                 FROM io ORDER BY event_index",
                &[],
            )
            .unwrap()
            .rows()
            .len(),
        2
    );
    assert_eq!(
        database
            .query("SELECT frame_index, address FROM frames ORDER BY frame_index", &[])
            .unwrap()
            .rows(),
        &[
            vec![Value::U64(0), Value::U64(u64::MAX)],
            vec![Value::U64(1), Value::U64(101)],
            vec![Value::U64(2), Value::U64(u64::MAX)],
        ]
    );
    assert_eq!(
        database
            .query("SELECT source_id, name, schema_version, data FROM sources", &[])
            .unwrap()
            .rows(),
        &[vec![
            Value::U64(u64::MAX),
            Value::Text("unknown_source".into()),
            Value::U64(u64::from(u16::MAX)),
            Value::Bytes(vec![0, 255, 1]),
        ]]
    );
    let tables = database
        .query(
            "SELECT table_name FROM information_schema.tables
             WHERE table_schema = 'main' AND table_name <> '__seismograph_sql'
             ORDER BY table_name",
            &[],
        )
        .unwrap();
    assert_eq!(
        tables.rows(),
        &[
            vec![Value::Text("allocations".into())],
            vec![Value::Text("cache".into())],
            vec![Value::Text("enum_values".into())],
            vec![Value::Text("frames".into())],
            vec![Value::Text("general".into())],
            vec![Value::Text("io".into())],
            vec![Value::Text("recording_policies".into())],
            vec![Value::Text("runtime".into())],
            vec![Value::Text("snapshot".into())],
            vec![Value::Text("sources".into())],
            vec![Value::Text("symbols".into())],
            vec![Value::Text("threads".into())],
        ]
    );
    database.query("SELECT * FROM runtime_activity", &[]).unwrap_err();
    database.query("SELECT * FROM io_operations", &[]).unwrap_err();
    database.query("SELECT * FROM cache_tier_statistics", &[]).unwrap_err();
}

#[test]
fn query_is_read_only_and_preserves_supported_scalars() {
    let database = database();
    for sql in [
        "DELETE FROM snapshot",
        "SELECT 1; SELECT 2",
        "SELECT ?::UBIGINT",
        "SELECT 'invalid'::UBIGINT",
        "SELECT [1,2]",
        "SELECT * FROM read_csv('missing.csv')",
    ] {
        database.query(sql, &[]).unwrap_err();
    }
    assert_eq!(
        database
            .query(
                "SELECT ?::UBIGINT, ?::HUGEINT, ?::DOUBLE, ?::VARCHAR, ?::BLOB, NULL",
                &[
                    Value::U64(u64::MAX),
                    Value::I128(i128::MIN),
                    Value::F64(1.25),
                    Value::Text("line\nbreak".into()),
                    Value::Bytes(vec![0, 255]),
                ],
            )
            .unwrap()
            .rows(),
        &[vec![
            Value::U64(u64::MAX),
            Value::I128(i128::MIN),
            Value::F64(1.25),
            Value::Text("line\nbreak".into()),
            Value::Bytes(vec![0, 255]),
            Value::Null,
        ]]
    );
}

#[test]
fn save_open_and_schema_validation_preserve_files() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("capture.duckdb");
    let database = database();
    database.save(&path).unwrap();
    let before = std::fs::read(&path).unwrap();
    let reopened = Database::open(&path).unwrap();
    assert_eq!(
        reopened.query("SELECT count(*) FROM snapshot", &[]).unwrap().rows(),
        &[vec![Value::I64(1)]]
    );
    assert_eq!(std::fs::read(&path).unwrap(), before);
    database.save(&path).unwrap_err();
    drop(reopened);

    let connection = duckdb::Connection::open(&path).unwrap();
    connection.execute("UPDATE __seismograph_sql SET schema_version = 11", []).unwrap();
    connection.execute_batch("CHECKPOINT").unwrap();
    drop(connection);
    let changed = std::fs::read(&path).unwrap();
    let error = Database::open(&path).unwrap_err();
    assert!(error.is_incompatible_database());
    assert_eq!(std::fs::read(&path).unwrap(), changed);
}

#[test]
fn unrelated_and_corrupt_files_are_not_schema_migrations() {
    let directory = tempfile::tempdir().unwrap();
    let unrelated = directory.path().join("unrelated.duckdb");
    let connection = duckdb::Connection::open(&unrelated).unwrap();
    connection
        .execute_batch("CREATE TABLE customer_data AS SELECT 42 AS value")
        .unwrap();
    drop(connection);
    let before = std::fs::read(&unrelated).unwrap();
    let error = Database::open(&unrelated).unwrap_err();
    assert!(!error.is_incompatible_database());
    assert!(error.source().is_some());
    assert_eq!(std::fs::read(unrelated).unwrap(), before);
}

#[test]
fn expected_raw_indexes_survive_reopen() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("capture.duckdb");
    database().save(&path).unwrap();
    let database = Database::open(&path).unwrap();
    let indexes = database
        .query(
            "SELECT table_name, index_name, expressions
             FROM duckdb_indexes()
             WHERE database_name = current_database() AND schema_name = 'main'
             ORDER BY table_name, index_name",
            &[],
        )
        .unwrap();
    assert_eq!(indexes.rows().len(), 6);
    assert!(indexes.rows().iter().any(|row| {
        row == &[
            Value::Text("runtime".into()),
            Value::Text("runtime_worker_id".into()),
            Value::Text("[worker_id]".into()),
        ]
    }));
}
