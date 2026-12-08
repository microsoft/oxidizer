// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![cfg_attr(coverage_nightly, feature(coverage_attribute))]
#![cfg_attr(coverage_nightly, coverage(off))]
#![deny(unsafe_code)]
#![expect(
    clippy::renamed_function_params,
    reason = "Display implementations use descriptive formatter names"
)]

//! Command-line access to Seismograph monitoring and snapshot data.
//!
//! <img src="https://media.githubusercontent.com/media/microsoft/oxidizer/refs/heads/main/crates/seismograph/docs/images/seismograph-monitor.png" alt="Seismograph live monitor connected to an Arty runtime, showing live event rates, connection info, and worker thread activity" />
//!
//! # Installation
//!
//! ```sh
//! cargo install seismograph_cli
//! ```
//!
//! # Usage
//!
//! ```sh
//! seismograph monitor                      # open the live terminal UI
//! seismograph view capture.seismograph     # open a saved snapshot in the UI
//! seismograph hotspot capture.seismograph  # write a Markdown hotspot report
//! ```
//!
//! # Human vs AI Analysis
//!
//! The interactive `monitor` and `view` commands are for human inspection of
//! live activity and saved snapshots. For AI agents and automated tools, use
//! [`seismograph_protocol`](https://docs.rs/seismograph_protocol) to connect to
//! a monitored process and [`seismograph_model`](https://docs.rs/seismograph_model)
//! to analyze recordings from code. You can also run `seismograph hotspot`
//! to produce a Markdown summary without an interactive terminal.

#[cfg(test)]
mod allocation_identities;
#[cfg(test)]
mod allocator_sources;
#[cfg(test)]
mod allocator_topology;
#[cfg(test)]
mod allocator_view;
mod commands;
#[cfg(any(test, feature = "monitor"))]
mod mimalloc_view;
#[cfg(test)]
mod snapshot_error;
#[cfg(any(test, feature = "monitor"))]
mod snapshot_symbols;

#[cfg(test)]
mod native_view {
    pub(crate) mod fixture;
}

use std::ffi::OsString;
use std::process::ExitCode;

use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(name = "seismograph", version, about, subcommand_required = true)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Opens the live application monitor.
    #[cfg(any(test, feature = "monitor"))]
    Monitor(commands::monitor::VerbArgs),
    /// Opens a saved native snapshot in the read-only interactive viewer.
    #[cfg(any(test, feature = "monitor"))]
    View(commands::monitor::ViewArgs),
    /// Writes a Markdown hotspot report for a saved snapshot.
    Hotspot(commands::hotspot::VerbArgs),
}

/// Runs the command-line interface with explicit process arguments.
///
/// The first argument names the executable. Commands use the filesystem.
/// Interactive commands also use the host terminal.
#[must_use]
pub fn execute(args: Vec<OsString>) -> ExitCode {
    let program = program_name(&args).to_owned();
    let cli = match Cli::try_parse_from(args) {
        Ok(cli) => cli,
        Err(error) => {
            let code = error.exit_code();
            let _ = error.print();
            return ExitCode::from(u8::try_from(code).unwrap_or(1));
        }
    };
    ExitCode::from(exit_code(run(cli), &program))
}

fn program_name(args: &[OsString]) -> &str {
    args.first()
        .and_then(|value| std::path::Path::new(value).file_stem())
        .and_then(|value| value.to_str())
        .unwrap_or("seismograph")
}

fn exit_code(result: Result<(), Box<dyn std::error::Error>>, program: &str) -> u8 {
    match result {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("{program}: {error}");
            2
        }
    }
}

fn run(cli: Cli) -> Result<(), Box<dyn std::error::Error>> {
    match cli.command {
        #[cfg(any(test, feature = "monitor"))]
        Command::Monitor(args) => commands::monitor::verb(args).map_err(Into::into),
        #[cfg(any(test, feature = "monitor"))]
        Command::View(args) => commands::monitor::view(args).map_err(Into::into),
        Command::Hotspot(args) => commands::hotspot::verb(args),
    }
}

#[cfg(test)]
mod tests {
    use clap::Parser as _;

    use super::Cli;

    #[test]
    fn diagnostics_use_the_executable_stem_not_a_command_argument() {
        let executable = std::path::Path::new("tools").join("renamed.exe").into_os_string();
        let args = [executable, "unknown".into()];

        assert_eq!(super::program_name(&args), "renamed");
        assert_eq!(super::program_name(&[]), "seismograph");
    }

    #[test]
    fn informational_and_invalid_invocations_use_standard_parser_results() {
        use clap::error::ErrorKind;

        for (args, expected) in [
            (&["--help"][..], ErrorKind::DisplayHelp),
            (&["--version"][..], ErrorKind::DisplayVersion),
            (&["unknown"][..], ErrorKind::InvalidSubcommand),
            (&["view"][..], ErrorKind::MissingRequiredArgument),
            (&["hotspot"][..], ErrorKind::MissingRequiredArgument),
            (&["hotspot", "capture.seismograph", "--config"][..], ErrorKind::InvalidValue),
        ] {
            let error = Cli::try_parse_from(std::iter::once("seismograph").chain(args.iter().copied()))
                .err()
                .unwrap();
            assert_eq!(error.kind(), expected, "{args:?}");
        }
    }

    #[test]
    fn hotspot_accepts_a_snapshot_path_and_an_optional_configuration_path() {
        let cli = Cli::try_parse_from([
            "seismograph",
            "hotspot",
            "capture with spaces.seismograph",
            "--config",
            "analyzer.json",
        ])
        .unwrap();
        let super::Command::Hotspot(args) = cli.command else {
            panic!("expected hotspot command");
        };

        assert_eq!(args.snapshot_file, std::path::Path::new("capture with spaces.seismograph"));
        assert_eq!(args.config.as_deref(), Some(std::path::Path::new("analyzer.json")));
    }
}
