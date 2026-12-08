// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::fmt::{self, Write as _};
use std::path::Path;

use clap::{Args, Subcommand};
use seismograph::recorder::{Configuration, Policy};
use seismograph_protocol::io::MonitorIo;
use seismograph_protocol::message::{RecordingConfiguration, RecordingPolicy};
use seismograph_protocol::monitor::MonitorDescriptor;

use super::{control, terminal_text};

mod profile;
mod snapshot;
mod start;
mod stop;
mod timed;

#[cfg(test)]
pub(crate) use profile::ProfileArg;
pub(crate) use profile::ProfileArgs;

/// Arguments for live recording and snapshot operations.
#[derive(Args, Debug)]
pub(crate) struct VerbArgs {
    #[command(subcommand)]
    pub(crate) command: Command,
}

#[derive(Subcommand, Debug)]
pub(crate) enum Command {
    /// Starts recording and leaves it active.
    Start(start::StartArgs),
    /// Captures a snapshot from the current recording.
    Snapshot(snapshot::SnapshotArgs),
    /// Stops every recording category.
    Stop(stop::StopArgs),
    /// Records for a duration, captures a snapshot, and stops.
    Timed(timed::TimedArgs),
}

// #[gamma::skip(fn_value.ok, reason = "the command dispatcher delegates to injected, directly tested lifecycle functions; native process discovery is not a deterministic unit-test fixture")]
pub(crate) fn verb(args: VerbArgs) -> Result<(), Error> {
    let client = MonitorIo::new_native();
    match args.command {
        Command::Start(args) => {
            start::run(&args, &client)?;
            println!("recording started for process {}", args.process_id);
        }
        Command::Snapshot(args) => println!("{}", snapshot::run(&args, &client)?.display()),
        Command::Stop(args) => {
            stop::run(&args, &client)?;
            println!("recording stopped for process {}", args.process_id);
        }
        Command::Timed(args) => println!("{}", timed::run(&args, &client)?.display()),
    }
    Ok(())
}

fn target(client: &MonitorIo, process_id: u32) -> Result<MonitorDescriptor, Error> {
    control::target(client, process_id)
        .map(|monitor| monitor.descriptor)
        .map_err(|error| Error::stage("target process", error))
}

fn start_recording(client: &MonitorIo, process: &MonitorDescriptor, configuration: Configuration) -> Result<(), Error> {
    set_recording(client, process, protocol_configuration(configuration)).map_err(|error| Error::stage("start recording", error))
}

fn start_timed_recording(client: &MonitorIo, process: &MonitorDescriptor, configuration: Configuration) -> Result<(), Error> {
    set_recording(client, process, protocol_configuration(configuration)).map_err(|error| {
        let start = Error::stage("start recording", &error);
        if matches!(error, control::Error::RecordingUnconfirmed(_))
            && let Err(stop) = stop_recording(client, process)
        {
            return start.with_stop_failure(stop);
        }
        start
    })
}

fn protocol_configuration(configuration: Configuration) -> RecordingConfiguration {
    RecordingConfiguration {
        allocations: protocol_policy(configuration.policies.allocations),
        general_events: protocol_policy(configuration.policies.general_events),
        arc_dereferences: protocol_policy(configuration.policies.arc_dereferences),
        runtime_tasks: protocol_policy(configuration.policies.runtime_tasks),
        io: protocol_policy(configuration.policies.io),
        cache: protocol_policy(configuration.policies.cache),
        event_capacity_per_thread: u32::try_from(configuration.event_capacity_per_thread.get())
            .expect("validated event buffer capacity fits in u32"),
    }
}

fn protocol_policy(policy: Policy) -> RecordingPolicy {
    RecordingPolicy {
        enabled: policy.enabled,
        capture_backtraces: policy.capture_backtraces,
        sampling_one_in: u32::try_from(policy.event_sampling.get()).expect("validated event sampling denominator fits in u32"),
    }
}

fn stop_recording(client: &MonitorIo, process: &MonitorDescriptor) -> Result<(), control::Error> {
    set_recording(client, process, RecordingConfiguration::default())
}

fn set_recording(client: &MonitorIo, process: &MonitorDescriptor, configuration: RecordingConfiguration) -> Result<(), control::Error> {
    let confirmed = control::set_recording(client, process, configuration)?;
    if confirmed != configuration {
        return Err(control::Error::ConfigurationMismatch.unconfirmed());
    }
    Ok(())
}

#[derive(Debug)]
pub(crate) struct Error {
    message: String,
}

impl Error {
    fn stage(operation: &str, error: impl fmt::Display) -> Self {
        Self::message(&format!("failed to {operation}: {error}"))
    }

    fn saved_but_stop_failed(path: &Path, stop: impl fmt::Display) -> Self {
        Self::message(&format!("saved snapshot '{}' but failed to stop recording: {stop}", path.display()))
    }

    fn profile_file(operation: &str, path: &Path, error: impl fmt::Display) -> Self {
        Self::message(&format!("failed to {operation} profile file '{}': {error}", path.display()))
    }

    fn with_stop_failure(mut self, stop: impl fmt::Display) -> Self {
        write!(
            &mut self.message,
            ". Also failed to stop recording: {}",
            terminal_text(&stop.to_string())
        )
        .expect("writing formatted text to a String cannot fail");
        self
    }

    fn message(message: &str) -> Self {
        Self {
            message: terminal_text(message),
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for Error {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verb_propagates_invalid_process_id_errors_for_start_and_stop() {
        let start_error = verb(VerbArgs {
            command: Command::Start(start::StartArgs {
                process_id: 0,
                profile: ProfileArgs::default(),
            }),
        })
        .unwrap_err();
        assert!(start_error.to_string().contains("process ID must be greater than zero"));

        let stop_error = verb(VerbArgs {
            command: Command::Stop(stop::StopArgs { process_id: 0 }),
        })
        .unwrap_err();
        assert!(stop_error.to_string().contains("process ID must be greater than zero"));
    }
}
