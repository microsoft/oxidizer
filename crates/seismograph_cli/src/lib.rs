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
//! The `capture`, `hotspot`, and `list` commands are always available.
//! The default `monitor` feature adds the interactive `monitor` and `view`
//! commands.
//! Call [`execute`] to run the same parser from another Rust application.
//!
//! The `monitor` command opens a live terminal UI. The `view` command opens a
//! saved snapshot in the same UI.
//! The `list` command prints process IDs and names for live monitors.
//! The `capture` command controls recording and live snapshots:
//!
//! ```text
//! seismograph capture start 1234 --profile full
//! seismograph capture start 1234 --profile-file runtime-io.json
//! seismograph capture snapshot 1234 --output captures/investigation
//! seismograph capture stop 1234
//! seismograph capture timed 1234 --duration 10s --output captures/investigation
//! ```
//!
//! The `start` command leaves recording active. The `snapshot` command leaves
//! it active unless `--stop` is present. The `timed` command stops any active
//! recording before it starts a new session. It waits for the requested
//! duration, writes a snapshot, and stops recording.
//! The default `full` profile records every supported category with backtraces.
//! The command adds `.seismograph` to `--output` when needed.
//! Without `--output`, the generated file name is
//! `<application>-<process-id>-<instance-id>-<timestamp>.seismograph`.
//! A profile file is a JSON object. Its fields match
//! [`seismograph::recorder::Configuration`]. Omitted fields use their defaults,
//! and unknown fields are ignored for forward compatibility:
//!
//! ```json
//! {
//!   "runtime_tasks": {
//!     "enabled": true,
//!     "capture_backtraces": true,
//!     "event_sampling": 10
//!   },
//!   "io": {
//!     "enabled": true,
//!     "capture_backtraces": true,
//!     "event_sampling": 10
//!   },
//!   "event_capacity_per_thread": 2048
//! }
//! ```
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
    /// Controls recording and snapshots for one process.
    Capture(commands::capture::VerbArgs),
    /// Lists applications with a live Seismograph monitor.
    List(commands::list::VerbArgs),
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
        Command::Capture(args) => commands::capture::verb(args).map_err(Into::into),
        Command::List(args) => commands::list::verb(args),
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
    fn capture_supports_separate_and_timed_lifecycle_commands() {
        let error = Cli::try_parse_from(["seismograph", "capture"]).err().unwrap();
        assert_eq!(error.kind(), clap::error::ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand);
        let cli = Cli::try_parse_from([
            "seismograph",
            "capture",
            "timed",
            "42",
            "--duration",
            "10s",
            "--output",
            "captures/runtime",
            "--profile",
            "runtime-tasks",
        ])
        .unwrap();
        let super::Command::Capture(args) = cli.command else {
            panic!("expected capture command");
        };
        let crate::commands::capture::Command::Timed(args) = args.command else {
            panic!("expected timed capture command");
        };
        assert_eq!(args.process_id, 42);
        assert_eq!(args.duration, "10s".parse().unwrap());
        assert_eq!(args.output.as_deref(), Some(std::path::Path::new("captures/runtime.seismograph")));
        assert_eq!(
            args.profile,
            crate::commands::capture::ProfileArgs {
                preset: Some(crate::commands::capture::ProfileArg::RuntimeTasks),
                profile_file: None,
            }
        );

        let cli = Cli::try_parse_from(["seismograph", "capture", "start", "42", "--profile-file", "runtime-io.json"]).unwrap();
        let super::Command::Capture(args) = cli.command else {
            panic!("expected capture command");
        };
        let crate::commands::capture::Command::Start(args) = args.command else {
            panic!("expected start capture command");
        };
        assert_eq!(args.profile.profile_file.as_deref(), Some(std::path::Path::new("runtime-io.json")));
        Cli::try_parse_from([
            "seismograph",
            "capture",
            "start",
            "42",
            "--profile",
            "full",
            "--profile-file",
            "runtime-io.json",
        ])
        .err()
        .unwrap();

        #[cfg(unix)]
        {
            use std::ffi::OsStr;
            use std::os::unix::ffi::OsStrExt as _;

            let raw = OsStr::from_bytes(b"captures/raw-\xff");
            let expected = std::path::PathBuf::from(OsStr::from_bytes(b"captures/raw-\xff.seismograph"));
            let snapshot_cli = Cli::try_parse_from([
                OsStr::new("seismograph"),
                OsStr::new("capture"),
                OsStr::new("snapshot"),
                OsStr::new("42"),
                OsStr::new("--output"),
                raw,
            ])
            .unwrap();
            let super::Command::Capture(args) = snapshot_cli.command else {
                panic!("expected capture command");
            };
            let crate::commands::capture::Command::Snapshot(args) = args.command else {
                panic!("expected snapshot capture command");
            };
            assert_eq!(args.output.as_deref(), Some(expected.as_path()));

            let timed_cli = Cli::try_parse_from([
                OsStr::new("seismograph"),
                OsStr::new("capture"),
                OsStr::new("timed"),
                OsStr::new("42"),
                OsStr::new("--duration"),
                OsStr::new("10s"),
                OsStr::new("--output"),
                raw,
            ])
            .unwrap();
            let super::Command::Capture(args) = timed_cli.command else {
                panic!("expected capture command");
            };
            let crate::commands::capture::Command::Timed(args) = args.command else {
                panic!("expected timed capture command");
            };
            assert_eq!(args.output.as_deref(), Some(expected.as_path()));
        }
    }

    #[test]
    fn list_accepts_no_arguments() {
        let cli = Cli::try_parse_from(["seismograph", "list"]).unwrap();
        assert!(matches!(cli.command, super::Command::List(_)));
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
