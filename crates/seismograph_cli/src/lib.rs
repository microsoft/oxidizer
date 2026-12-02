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
//! The default `monitor` feature provides the `monitor`, `view`, and `hotspot`
//! commands. The first two commands use the terminal UI, live protocol, and
//! allocator views.
//! A build without default features still supports `--help` and `--version`,
//! but it has no subcommands.
//! Call [`execute`] to run the same parser from another Rust application.
//!
//! The `monitor` command opens a live terminal UI. The `view` command opens a
//! saved snapshot in the same UI.
//!
//! The `hotspot` command analyzes a saved snapshot and writes a Markdown report
//! to standard output. It does not need an interactive terminal:
//!
//! ```text
//! seismograph hotspot capture.seismograph > hotspots.md
//! seismograph hotspot capture.seismograph --config analyzer.json > hotspots.md
//! ```
//!
//! Each finding gives the observed evidence, its location, and a next step.
//! A runtime location identifies where the task was spawned, not where it spent CPU time.
//! The report groups runtime samples from the same spawn site across workers.
//!
//! The optional configuration file contains a JSON object. Its keys match the
//! fields of `seismograph_model::hotspot::Config`. Omitted fields keep their
//! defaults. Durations use Jiff strings such as `"5ms"`.
//! Counts and sizes are nonnegative integers. Size fields use bytes, and
//! percentage fields use whole percentages.
//! Unknown fields and invalid values produce an error. For example:
//!
//! ```json
//! {
//!   "contention_events": 25,
//!   "long_async_poll": "5ms",
//!   "max_findings": 40
//! }
//! ```

#[cfg(all(test, feature = "monitor"))]
mod allocation_identities;
#[cfg(all(test, feature = "monitor"))]
mod allocator_sources;
#[cfg(all(test, feature = "monitor"))]
mod allocator_topology;
#[cfg(all(test, feature = "monitor"))]
mod allocator_view;
mod commands;
#[cfg(feature = "monitor")]
mod mimalloc_view;
#[cfg(all(test, feature = "monitor"))]
mod snapshot_error;
#[cfg(feature = "monitor")]
mod snapshot_symbols;

#[cfg(all(test, feature = "monitor"))]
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
    #[cfg(feature = "monitor")]
    Monitor(commands::monitor::VerbArgs),
    /// Opens a saved native snapshot in the read-only interactive viewer.
    #[cfg(feature = "monitor")]
    View(commands::monitor::ViewArgs),
    /// Writes a Markdown hotspot report for a saved snapshot.
    #[cfg(feature = "monitor")]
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
        #[cfg(feature = "monitor")]
        Command::Monitor(args) => commands::monitor::verb(args).map_err(Into::into),
        #[cfg(feature = "monitor")]
        Command::View(args) => commands::monitor::view(args).map_err(Into::into),
        #[cfg(feature = "monitor")]
        Command::Hotspot(args) => commands::hotspot::verb(args),
    }
}

#[cfg(test)]
mod tests {
    use clap::{CommandFactory as _, Parser as _};

    use super::Cli;

    #[test]
    fn diagnostics_use_the_executable_stem_not_a_command_argument() {
        let executable = std::path::Path::new("tools").join("renamed.exe").into_os_string();
        let args = [executable, "unknown".into()];

        assert_eq!(super::program_name(&args), "renamed");
        assert_eq!(super::program_name(&[]), "seismograph");
    }

    #[test]
    fn help_version_and_unknown_commands_use_standard_parser_results() {
        let unknown = if cfg!(feature = "monitor") {
            clap::error::ErrorKind::InvalidSubcommand
        } else {
            clap::error::ErrorKind::UnknownArgument
        };
        for (argument, expected) in [
            ("--help", clap::error::ErrorKind::DisplayHelp),
            ("--version", clap::error::ErrorKind::DisplayVersion),
            ("unknown", unknown),
        ] {
            let error = Cli::try_parse_from(["seismograph", argument]).err().unwrap();
            assert_eq!(error.kind(), expected);
        }
    }

    #[test]
    fn command_list_matches_enabled_features() {
        let command = Cli::command();
        assert_eq!(command.find_subcommand("monitor").is_some(), cfg!(feature = "monitor"));
        assert_eq!(command.find_subcommand("view").is_some(), cfg!(feature = "monitor"));
        assert_eq!(command.find_subcommand("hotspot").is_some(), cfg!(feature = "monitor"));
    }

    #[cfg(feature = "monitor")]
    #[test]
    fn view_requires_a_snapshot_path() {
        let error = Cli::try_parse_from(["seismograph", "view"]).err().unwrap();
        assert_eq!(error.kind(), clap::error::ErrorKind::MissingRequiredArgument);
    }

    #[cfg(feature = "monitor")]
    #[test]
    fn hotspot_requires_a_snapshot_and_accepts_an_optional_configuration_path() {
        let error = Cli::try_parse_from(["seismograph", "hotspot"]).err().unwrap();
        insta::assert_debug_snapshot!(error.kind(), @"MissingRequiredArgument");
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
        insta::assert_debug_snapshot!((args.snapshot_file, args.config), @r#"
        (
            "capture with spaces.seismograph",
            Some(
                "analyzer.json",
            ),
        )
        "#);
        let error = Cli::try_parse_from(["seismograph", "hotspot", "capture.seismograph", "--config"])
            .err()
            .unwrap();
        insta::assert_debug_snapshot!(error.kind(), @"InvalidValue");
    }
}
