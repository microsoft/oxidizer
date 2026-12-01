// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use duckdb::core::LogicalTypeId;
use duckdb::types::{ToSql, ToSqlOutput, ValueRef};
use duckdb::{Connection, params_from_iter};

use crate::{Error, QueryResult, Value, names};

pub(crate) fn execute(connection: &Connection, sql: &str, params: &[Value]) -> Result<QueryResult, Error> {
    validate(connection, sql)?;
    connection.execute_batch("BEGIN TRANSACTION READ ONLY").map_err(Error::database)?;
    let result = materialize(connection, sql, params);
    let rollback = connection.execute_batch("ROLLBACK");
    match (result, rollback) {
        (result, Ok(())) => result,
        (Ok(_), Err(source)) => Err(Error::caused("failed to finish read-only query", source)),
        (Err(error), Err(source)) => Err(Error::caused(format!("{error}; failed to finish read-only query"), source)),
    }
}

fn validate(connection: &Connection, sql: &str) -> Result<(), Error> {
    // DuckDB's serializer accepts SELECT statements only and parses the whole
    // input, unlike prepare(), which does not expose a statement count.
    // Cache only the fixed serializer. DuckDB retains the last native result
    // in an idle cached handle: one SQL-description JSON here, not user rows.
    let serialized: String = {
        let mut statement = connection
            .prepare_cached("SELECT CAST(json_serialize_sql(?) AS VARCHAR)")
            .map_err(|source| Error::caused("failed to parse query", source))?;
        match statement.query_row([sql], |row| row.get(0)) {
            Ok(serialized) => serialized,
            Err(source) => {
                statement.discard();
                return Err(Error::caused("failed to parse query", source));
            }
        }
    };
    let parsed: serde_json::Value =
        serde_json::from_str(&serialized).map_err(|source| Error::caused("failed to read native query description", source))?;
    if parsed.get("error").and_then(serde_json::Value::as_bool) != Some(false) {
        return Err(Error::message(format!("query must be a read-only SELECT: {serialized}")));
    }
    let statements = parsed
        .get("statements")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| Error::message("native query description has no statement list"))?;
    if statements.len() != 1 {
        return Err(Error::message("query must contain exactly one SELECT statement"));
    }
    Ok(())
}

fn materialize(connection: &Connection, sql: &str, params: &[Value]) -> Result<QueryResult, Error> {
    let mut statement = connection.prepare(sql).map_err(Error::database)?;
    let mut rows = statement
        .query(params_from_iter(params.iter().map(Parameter)))
        .map_err(Error::database)?;
    let metadata = rows.as_ref().expect("query has executed and no rows have been consumed");
    let mut columns = Vec::with_capacity(metadata.column_count());
    for index in 0..metadata.column_count() {
        let name = metadata.column_name(index).map_err(Error::database)?;
        let kind = metadata.column_logical_type(index).id();
        if !supported(kind) {
            return Err(Error::message(format!(
                "unsupported SQL result type {kind:?} for column {name}; use an explicit SQL cast"
            )));
        }
        columns.push(names::column(name));
    }
    let mut values = Vec::new();
    while let Some(row) = rows.next().map_err(Error::database)? {
        let mut cells = Vec::with_capacity(columns.len());
        for index in 0..columns.len() {
            cells.push(value(row.get_ref(index).map_err(Error::database)?)?);
        }
        values.push(cells);
    }
    Ok(QueryResult { columns, rows: values })
}

fn supported(kind: LogicalTypeId) -> bool {
    matches!(
        kind,
        LogicalTypeId::SqlNull
            | LogicalTypeId::Boolean
            | LogicalTypeId::Tinyint
            | LogicalTypeId::Smallint
            | LogicalTypeId::Integer
            | LogicalTypeId::Bigint
            | LogicalTypeId::Hugeint
            | LogicalTypeId::UTinyint
            | LogicalTypeId::USmallint
            | LogicalTypeId::UInteger
            | LogicalTypeId::UBigint
            | LogicalTypeId::UHugeint
            | LogicalTypeId::Float
            | LogicalTypeId::Double
            | LogicalTypeId::Varchar
            | LogicalTypeId::Blob
    )
}

fn value(value: ValueRef<'_>) -> Result<Value, Error> {
    let value = match value {
        ValueRef::Null => Value::Null,
        ValueRef::Boolean(value) => Value::Bool(value),
        ValueRef::TinyInt(value) => Value::I64(i64::from(value)),
        ValueRef::SmallInt(value) => Value::I64(i64::from(value)),
        ValueRef::Int(value) => Value::I64(i64::from(value)),
        ValueRef::BigInt(value) => Value::I64(value),
        ValueRef::HugeInt(value) => Value::I128(value),
        ValueRef::UTinyInt(value) => Value::U64(u64::from(value)),
        ValueRef::USmallInt(value) => Value::U64(u64::from(value)),
        ValueRef::UInt(value) => Value::U64(u64::from(value)),
        ValueRef::UBigInt(value) => Value::U64(value),
        ValueRef::UHugeInt(value) => Value::U128(value),
        ValueRef::Float(value) => Value::F64(f64::from(value)),
        ValueRef::Double(value) => Value::F64(value),
        ValueRef::Text(value) => Value::Text(
            std::str::from_utf8(value)
                .map_err(|source| Error::caused("query returned invalid UTF-8", source))?
                .to_owned(),
        ),
        ValueRef::Blob(value) => Value::Bytes(value.to_owned()),
        other => return Err(Error::message(format!("unsupported SQL result type {:?}", other.data_type()))),
    };
    Ok(value)
}

struct Parameter<'a>(&'a Value);

impl ToSql for Parameter<'_> {
    fn to_sql(&self) -> duckdb::Result<ToSqlOutput<'_>> {
        match self.0 {
            Value::Null => Ok(ToSqlOutput::Borrowed(ValueRef::Null)),
            Value::Bool(value) => value.to_sql(),
            Value::I64(value) => value.to_sql(),
            Value::U64(value) => value.to_sql(),
            Value::I128(value) => value.to_sql(),
            Value::U128(value) => value.to_sql(),
            Value::F64(value) => value.to_sql(),
            Value::Text(value) => value.to_sql(),
            Value::Bytes(value) => value.to_sql(),
        }
    }
}
