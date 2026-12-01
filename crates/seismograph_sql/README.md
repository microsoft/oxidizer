<div align="center">
 <img src="https://raw.githubusercontent.com/microsoft/oxidizer/refs/heads/main/logo.svg" alt="Seismograph Sql Logo" width="96">

# Seismograph Sql

[![crate.io](https://img.shields.io/crates/v/seismograph_sql.svg)](https://crates.io/crates/seismograph_sql)
[![docs.rs](https://docs.rs/seismograph_sql/badge.svg)](https://docs.rs/seismograph_sql)
[![MSRV](https://img.shields.io/crates/msrv/seismograph_sql)](https://crates.io/crates/seismograph_sql)
[![CI](https://github.com/microsoft/oxidizer/actions/workflows/anvil-pr.yml/badge.svg)](https://github.com/microsoft/oxidizer/actions/workflows/anvil-pr.yml)
[![Coverage](https://codecov.io/gh/microsoft/oxidizer/graph/badge.svg?token=FCUG0EL5TI)](https://codecov.io/gh/microsoft/oxidizer)
[![License](https://img.shields.io/badge/license-MIT-blue.svg)](https://github.com/microsoft/oxidizer/blob/main/LICENSE)
<a href="https://github.com/microsoft/oxidizer"><img src="https://raw.githubusercontent.com/microsoft/oxidizer/refs/heads/main/logo.svg" alt="This crate was developed as part of the Oxidizer project" width="20"></a>

</div>

Read-only SQL access to raw data from one Seismograph snapshot.

[`Database::from_model`][__link0] projects the retained capture in a
[`seismograph_model::Model`][__link1] into an in-memory DuckDB database. The adapter
copies raw capture data. It does not reconstruct task lifecycles, pair I/O
operations, calculate statistics, or run hotspot analysis.

[`Database::save`][__link2] writes the database to a new file. [`Database::open`][__link3]
opens a saved database without loading the source snapshot. Saved databases
use a versioned schema. This crate rejects older and incomplete schemas.

## Example

```rust
use seismograph_sql::{Database, Value};

let bytes = std::fs::read("capture.seismograph")?;
let snapshot = seismograph::snapshot::decode(&bytes)?;
let model = seismograph_model::Model::from_snapshot(snapshot)?;
let database = Database::from_model(&model)?;
let result = database.query(
    "SELECT event_index, kind FROM general
     WHERE thread_id = ? ORDER BY event_index LIMIT 25",
    &[Value::U64(7)],
)?;
println!("{result}");
```

## Query contract

[`Database::query`][__link4] runs exactly one read-only `SELECT` statement. This
includes a statement that starts with `WITH`. Bind data values with `?`
parameters. Parameters cannot replace table or column names.

Results own their rows. The database does not add a row limit. Use filters,
aggregation, and `LIMIT` to control memory use. Use `ORDER BY` when row order
matters.

The query API disables external file access and automatic extension loading.
It also locks the DuckDB configuration. These controls do not make hostile
SQL or database files safe.

## Raw schema

Schema version 12 contains these public tables:

|Table|Data|
|-----|----|
|`snapshot`|Capture duration, clock, and event counters.|
|`recording_policies`|The six source recording policies.|
|`threads`|Raw thread-log records in source order.|
|`allocations`|Allocation, deallocation, and reallocation events.|
|`runtime`|Runtime events.|
|`io`|I/O events.|
|`cache`|Cache events.|
|`general`|General and Arc-dereference events.|
|`frames`|Ordered addresses for each distinct nonempty stack.|
|`symbols`|Raw symbol records.|
|`sources`|Raw source sections, including opaque bytes.|
|`enum_values`|Names and captions for numeric enum codes.|

Each event belongs to one physical event table. There is no shared `events`
table. `event_index` is the event position in the complete source snapshot.
Event tables retain source sequence numbers, timestamp ticks, payload fields,
nullable values, and all 64 bits of IDs and counters.

The `frames` table retains frame order and recursive addresses. Events that
share the same captured stack share one `stack_id`. Join `frames` to
`symbols` with a left join because symbols can be absent or repeated.

The `sources.data` column retains opaque source bytes without decoding them.
The adapter reads only the lossless capture held by `seismograph_model`.

Six non-unique indexes support ad hoc filters. Each event table has an index
on `thread_id`. The `runtime` table also has an index on `worker_id`.

## Schema discovery

Query `information_schema.columns`, `duckdb_tables()`, and
`duckdb_indexes()` to inspect the live schema. `SHOW`, `DESCRIBE`, `PRAGMA`,
and `EXPLAIN` are not accepted because the public query API accepts only
`SELECT`.

```sql
SELECT table_name, column_name, data_type, is_nullable
FROM information_schema.columns
WHERE table_catalog = current_database() AND table_schema = 'main'
ORDER BY table_name, ordinal_position
```


<hr/>
<sub>
This crate was developed as part of <a href="https://github.com/microsoft/oxidizer">The Oxidizer Project</a>. Browse this crate's <a href="https://github.com/microsoft/oxidizer/tree/main/crates/seismograph_sql">source code</a>.
</sub>

 [__cargo_doc2readme_dependencies_info]: ggGmYW0CYXZlMC43LjNhdIQborR2_k_xJd4bTcf2krrNPIcbP72Pw1UdRjkbim_eMDe2BBthYvRhcoQblYrtNhTAH3Ibu0zQHfBh1ckb8BYMAMnuUVgbtSDtQe5rxyhhZIKCcXNlaXNtb2dyYXBoX21vZGVsZTAuMS4wgm9zZWlzbW9ncmFwaF9zcWxlMC4xLjA
 [__link0]: https://docs.rs/seismograph_sql/0.1.0/seismograph_sql/?search=Database::from_model
 [__link1]: https://docs.rs/seismograph_model/0.1.0/seismograph_model/?search=Model
 [__link2]: https://docs.rs/seismograph_sql/0.1.0/seismograph_sql/?search=Database::save
 [__link3]: https://docs.rs/seismograph_sql/0.1.0/seismograph_sql/?search=Database::open
 [__link4]: https://docs.rs/seismograph_sql/0.1.0/seismograph_sql/?search=Database::query
