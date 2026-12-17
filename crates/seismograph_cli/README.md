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

<img src="https://media.githubusercontent.com/media/microsoft/oxidizer/refs/heads/main/crates/seismograph/docs/images/seismograph-monitor.png" alt="Seismograph live monitor connected to an Arty runtime, showing live event rates, connection info, and worker thread activity" />

## Installation

```sh
cargo install seismograph_cli
```

## Usage

```sh
seismograph monitor                            # open the live terminal UI
seismograph view capture.seismograph           # open a saved snapshot in the UI
seismograph list                               # list processes with live monitors
seismograph capture timed 1234 --duration 10s  # capture a timed snapshot
seismograph hotspot capture.seismograph        # write a Markdown hotspot report
```

## Finding live monitors on Unix

`seismograph list` and `seismograph monitor` search both the runtime
directory and `/tmp`. If a monitor cannot write to `$XDG_RUNTIME_DIR/seismograph`,
it tries a private directory under `/tmp` and prints the path to standard error.

The CLI must see the same `/tmp` as the application to find that monitor.
Containers and services with `PrivateTmp=true` can have a separate `/tmp`.
In that case, run the CLI in the same environment as the application.

## Human vs AI Analysis

The interactive `monitor` and `view` commands are for human inspection of
live activity and saved snapshots. For AI agents and automated tools, use
[`seismograph_protocol`][__link0] to connect to
a monitored process and [`seismograph_model`][__link1]
to analyze recordings from code. You can also run `seismograph hotspot`
to produce a Markdown summary without an interactive terminal.


<hr/>
<sub>
This crate was developed as part of <a href="https://github.com/microsoft/oxidizer">The Oxidizer Project</a>. Browse this crate's <a href="https://github.com/microsoft/oxidizer/tree/main/crates/seismograph_cli">source code</a>.
</sub>

 [__link0]: https://docs.rs/seismograph_protocol
 [__link1]: https://docs.rs/seismograph_model
