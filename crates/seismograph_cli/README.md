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

The `capture`, `hotspot`, and `list` commands are always available.
The default `monitor` feature adds the interactive `monitor` and `view`
commands.
Call [`execute`][__link0] to run the same parser from another Rust application.

The `monitor` command opens a live terminal UI. The `view` command opens a
saved snapshot in the same UI.
The `list` command prints process IDs and names for live monitors.
The `capture` command controls recording and live snapshots:

```text
seismograph capture start 1234 --profile full
seismograph capture start 1234 --profile-file runtime-io.json
seismograph capture snapshot 1234 --output captures/investigation
seismograph capture stop 1234
seismograph capture timed 1234 --duration 10s --output captures/investigation
```

The `start` command leaves recording active. The `snapshot` command leaves
it active unless `--stop` is present. The `timed` command stops any active
recording before it starts a new session. It waits for the requested
duration, writes a snapshot, and stops recording.
The default `full` profile records every supported category with backtraces.
The command adds `.seismograph` to `--output` when needed.
Without `--output`, the generated file name is
`<application>-<process-id>-<instance-id>-<timestamp>.seismograph`.
A profile file is a JSON object. Its fields match
[`seismograph::recorder::Configuration`][__link1]. Omitted fields use their defaults,
and unknown fields are ignored for forward compatibility:

```json
{
  "runtime_tasks": {
    "enabled": true,
    "capture_backtraces": true,
    "event_sampling": 10
  },
  "io": {
    "enabled": true,
    "capture_backtraces": true,
    "event_sampling": 10
  },
  "event_capacity_per_thread": 2048
}
```

The `hotspot` command analyzes a saved snapshot and writes a Markdown report
to standard output. It does not need an interactive terminal:

```text
seismograph hotspot capture.seismograph > hotspots.md
seismograph hotspot capture.seismograph --config analyzer.json > hotspots.md
```

Each finding gives the observed evidence, its location, and a next step.
A runtime location identifies where the task was spawned, not where it spent CPU time.
The report groups runtime samples from the same spawn site across workers.

The optional configuration file contains a JSON object. Its keys match the
fields of `seismograph_model::hotspot::Config`. Omitted fields keep their
defaults. Durations use Jiff strings such as `"5ms"`.
Counts and sizes are nonnegative integers. Size fields use bytes, and
percentage fields use whole percentages.
Unknown fields and invalid values produce an error. For example:

```json
{
  "contention_events": 25,
  "long_async_poll": "5ms",
  "max_findings": 40
}
```


<hr/>
<sub>
This crate was developed as part of <a href="https://github.com/microsoft/oxidizer">The Oxidizer Project</a>. Browse this crate's <a href="https://github.com/microsoft/oxidizer/tree/main/crates/seismograph_cli">source code</a>.
</sub>

 [__cargo_doc2readme_dependencies_info]: ggGmYW0CYXZlMC43LjNhdIQborR2_k_xJd4bTcf2krrNPIcbP72Pw1UdRjkbim_eMDe2BBthYvRhcoQbx6HdxwkBlAQb0EWVCX4KaWYbp4KbxgJsJwUboikOEUZk8vxhZIKCa3NlaXNtb2dyYXBoZTAuNi4wgm9zZWlzbW9ncmFwaF9jbGllMC42LjA
 [__link0]: https://docs.rs/seismograph_cli/0.6.0/seismograph_cli/fn.execute.html
 [__link1]: https://docs.rs/seismograph/0.6.0/seismograph/?search=recorder::Configuration
