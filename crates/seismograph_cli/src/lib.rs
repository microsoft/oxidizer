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
//! seismograph monitor                            # open the live terminal UI
//! seismograph view capture.seismograph           # open a saved snapshot in the UI
//! seismograph list                               # list processes with live monitors
//! seismograph capture timed 1234 --duration 10s  # capture a timed snapshot
//! seismograph hotspot capture.seismograph        # write a Markdown hotspot report
//! ```
//!
//! # Finding live monitors on Unix
//!
//! `seismograph list` and `seismograph monitor` search both the runtime
//! directory and `/tmp`. If a monitor cannot write to `$XDG_RUNTIME_DIR/seismograph`,
//! it tries a private directory under `/tmp` and prints the path to standard error.
//!
//! The CLI must see the same `/tmp` as the application to find that monitor.
//! Containers and services with `PrivateTmp=true` can have a separate `/tmp`.
//! In that case, run the CLI in the same environment as the application.
//!
//! # Human vs AI Analysis
//!
//! The interactive `monitor` and `view` commands are for human inspection of
//! live activity and saved snapshots. For AI agents and automated tools, use
//! [`seismograph_protocol`](https://docs.rs/seismograph_protocol) to connect to
//! a monitored process and [`seismograph_model`](https://docs.rs/seismograph_model)
//! to analyze recordings from code. You can also run `seismograph hotspot`
//! to produce a Markdown summary without an interactive terminal.

mod commands;
#[cfg(any(test, feature = "monitor"))]
mod mimalloc_view;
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
            // #[gamma::skip(fallback.unwrap_or_to_default, literal.int_decrement, literal.int_increment, tag = "equivalent", reason = "Clap returns only exit codes zero and two, so conversion to u8 always succeeds.")]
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
    fn successful_and_failed_commands_return_distinct_exit_codes() {
        assert_eq!(super::exit_code(Ok(()), "seismograph"), 0);
        assert_eq!(super::exit_code(Err("command failed".into()), "seismograph"), 2);
    }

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
