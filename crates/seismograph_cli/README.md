<div align="center">
 <img src="https://raw.githubusercontent.com/microsoft/oxidizer/refs/heads/main/logo.svg" alt="Seismograph Cli Logo" width="96">

# Seismograph Cli

[![crate.io](https://img.shields.io/crates/v/seismograph_cli.svg)](https://crates.io/crates/seismograph_cli)
[![docs.rs](https://docs.rs/seismograph_cli/badge.svg)](https://docs.rs/seismograph_cli)
[![MSRV](https://img.shields.io/crates/msrv/seismograph_cli)](https://crates.io/crates/seismograph_cli)
[![CI](https://github.com/microsoft/oxidizer/actions/workflows/anvil-pr.yml/badge.svg)](https://github.com/microsoft/oxidizer/actions/workflows/anvil-pr.yml)
[![Coverage](https://codecov.io/gh/microsoft/oxidizer/graph/badge.svg?token=FCUG0EL5TI)](https://codecov.io/gh/microsoft/oxidizer)
[![License](https://img.shields.io/badge/license-MIT-blue.svg)](https://github.com/microsoft/oxidizer/blob/main/LICENSE)
<a href="https://github.com/microsoft/oxidizer"><img src="https://raw.githubusercontent.com/microsoft/oxidizer/refs/heads/main/logo.svg" alt="This crate was developed as part of the Oxidizer project" width="20"></a>

</div>

Command-line access to Seismograph monitoring and snapshot data.

The default build enables both command groups:

|Feature|Commands|Main dependencies|
|-------|--------|-----------------|
|`monitor`|`monitor`, `view`|Terminal UI, live protocol, and allocator views.|
|`execute`|`execute`|Bundled DuckDB and cache hashing.|

Disable default features to build one group without the dependencies of the
other group. A build with no features still supports `--help` and
`--version`, but it has no subcommands.
Call [`execute`][__link0] to run the same parser from another Rust application.

The `monitor` command opens a live terminal UI. The `view` command opens a
saved snapshot in the same UI. The `execute` command runs one read-only SQL
`SELECT` against raw snapshot tables and writes diagnostic rows to standard
output.

The first `execute` call creates a `.duckdb` database, a `.duckdb.meta`
manifest, and an empty `.duckdb.lock` file. A matching cache opens without
decoding the snapshot. A changed snapshot rebuilds an owned cache. An owned
cache with an older SQL schema also rebuilds under the exclusive lock.
Corrupt, incomplete, foreign, and aliased files are not overwritten.


<hr/>
<sub>
This crate was developed as part of <a href="https://github.com/microsoft/oxidizer">The Oxidizer Project</a>. Browse this crate's <a href="https://github.com/microsoft/oxidizer/tree/main/crates/seismograph_cli">source code</a>.
</sub>

 [__cargo_doc2readme_dependencies_info]: ggGmYW0CYXZlMC43LjNhdIQborR2_k_xJd4bTcf2krrNPIcbP72Pw1UdRjkbim_eMDe2BBthYvRhcoQbVFMVpOV88NwbzefCx3QmcOwbOiMUr8gl-NIb4aJAH1XAsjthZIGCb3NlaXNtb2dyYXBoX2NsaWUwLjYuMA
 [__link0]: https://docs.rs/seismograph_cli/0.6.0/seismograph_cli/fn.execute.html
