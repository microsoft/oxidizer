// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::ffi::OsStr;
use std::fmt;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use clap::{Args, Subcommand, ValueEnum};
use jiff::fmt::friendly::SpanParser;
use seismograph_model::recording::{Client, Process, Profile};

/// Arguments for live recording and snapshot operations.
#[derive(Args, Debug)]
pub(crate) struct VerbArgs {
    #[command(subcommand)]
    pub(crate) command: Command,
}

#[derive(Subcommand, Debug)]
pub(crate) enum Command {
    /// Starts recording and leaves it active.
    Start(StartArgs),
    /// Captures a snapshot from the current recording.
    Snapshot(SnapshotArgs),
    /// Stops every recording category.
    Stop(StopArgs),
    /// Records for a duration, captures a snapshot, and stops.
    Timed(TimedArgs),
}

#[derive(Args, Debug)]
pub(crate) struct StartArgs {
    /// Operating-system process ID with an active Seismograph monitor.
    #[arg(value_name = "PROCESS-ID")]
    pub(crate) process_id: u32,
    /// Recording profile to apply.
    #[arg(long, value_enum, default_value_t)]
    pub(crate) profile: ProfileArg,
}

#[derive(Args, Debug)]
pub(crate) struct SnapshotArgs {
    /// Operating-system process ID with an active Seismograph monitor.
    #[arg(value_name = "PROCESS-ID")]
    pub(crate) process_id: u32,
    /// Snapshot output path. The command adds .seismograph when needed.
    #[arg(short, long, value_name = "SNAPSHOT", value_parser = parse_output_path)]
    pub(crate) output: Option<PathBuf>,
    /// Stops recording after the snapshot write attempt.
    #[arg(long)]
    pub(crate) stop: bool,
}

#[derive(Args, Debug)]
pub(crate) struct StopArgs {
    /// Operating-system process ID with an active Seismograph monitor.
    #[arg(value_name = "PROCESS-ID")]
    pub(crate) process_id: u32,
}

#[derive(Args, Debug)]
pub(crate) struct TimedArgs {
    /// Operating-system process ID with an active Seismograph monitor.
    #[arg(value_name = "PROCESS-ID")]
    pub(crate) process_id: u32,
    /// Recording time, such as `250ms`, `10s`, `2m`, or `1h`.
    #[arg(long, value_name = "DURATION")]
    pub(crate) duration: WaitDuration,
    /// Snapshot output path. The command adds .seismograph when needed.
    #[arg(short, long, value_name = "SNAPSHOT", value_parser = parse_output_path)]
    pub(crate) output: Option<PathBuf>,
    /// Recording profile to apply.
    #[arg(long, value_enum, default_value_t)]
    pub(crate) profile: ProfileArg,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, ValueEnum)]
pub(crate) enum ProfileArg {
    #[default]
    Full,
    Allocations,
    GeneralEvents,
    ArcDereferences,
    RuntimeTasks,
    Io,
    Cache,
}

impl From<ProfileArg> for Profile {
    fn from(profile: ProfileArg) -> Self {
        match profile {
            ProfileArg::Full => Self::Full,
            ProfileArg::Allocations => Self::Allocations,
            ProfileArg::GeneralEvents => Self::GeneralEvents,
            ProfileArg::ArcDereferences => Self::ArcDereferences,
            ProfileArg::RuntimeTasks => Self::RuntimeTasks,
            ProfileArg::Io => Self::Io,
            ProfileArg::Cache => Self::Cache,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct WaitDuration(Duration);

impl FromStr for WaitDuration {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        SpanParser::new()
            .parse_unsigned_duration(value)
            .map(Self)
            .map_err(|error| error.to_string())
    }
}

pub(crate) fn verb(args: VerbArgs) -> Result<(), Error> {
    let client = Client::new();
    match args.command {
        Command::Start(args) => start(&args, &client),
        Command::Snapshot(args) => snapshot(&args, &client),
        Command::Stop(args) => stop(&args, &client),
        Command::Timed(args) => timed(&args, &client),
    }
}

fn start(args: &StartArgs, client: &Client) -> Result<(), Error> {
    let process = target(client, args.process_id)?;
    let recording = process
        .start_recording(args.profile.into())
        .map_err(|error| Error::stage("start recording", error))?;
    println!("recording started for process {}", recording.process().process_id());
    drop(recording);
    Ok(())
}

fn snapshot(args: &SnapshotArgs, client: &Client) -> Result<(), Error> {
    let process = target(client, args.process_id)?;
    let capture = snapshot_path(&process, args.output.as_deref()).and_then(|path| {
        prepare_output(&path)?;
        capture_to(&process, path)
    });
    let path = if args.stop {
        finish(capture, process.stop_recording())?
    } else {
        capture?
    };
    println!("{}", path.display());
    Ok(())
}

fn stop(args: &StopArgs, client: &Client) -> Result<(), Error> {
    let process = target(client, args.process_id)?;
    process.stop_recording().map_err(|error| Error::stage("stop recording", error))?;
    println!("recording stopped for process {}", process.process_id());
    Ok(())
}

fn timed(args: &TimedArgs, client: &Client) -> Result<(), Error> {
    let process = target(client, args.process_id)?;
    let path = snapshot_path(&process, args.output.as_deref())?;
    prepare_output(&path)?;
    let recording = process
        .start_recording(args.profile.into())
        .map_err(|error| Error::stage("start recording", error))?;
    std::thread::sleep(args.duration.0);
    let capture = capture_to(recording.process(), path);
    let path = finish(capture, recording.stop())?;
    println!("{}", path.display());
    Ok(())
}

fn target(client: &Client, process_id: u32) -> Result<Process, Error> {
    client.target(process_id).map_err(|error| Error::stage("target process", error))
}

fn prepare_output(output: &Path) -> Result<(), Error> {
    let Some(parent) = output.parent().filter(|parent| !parent.as_os_str().is_empty()) else {
        return Ok(());
    };
    std::fs::create_dir_all(parent).map_err(|error| Error::stage("prepare output directory", error))
}

fn snapshot_path(process: &Process, output: Option<&Path>) -> Result<PathBuf, Error> {
    if let Some(output) = output {
        return Ok(output.to_owned());
    }
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| Error::stage("read system clock", error))?
        .as_nanos();
    Ok(default_file_name(process.name(), process.process_id(), &process.instance_id(), timestamp).into())
}

fn capture_to(process: &Process, path: PathBuf) -> Result<PathBuf, Error> {
    let snapshot = process
        .capture_snapshot()
        .map_err(|error| Error::stage("capture snapshot", error))?;
    std::fs::write(&path, snapshot.as_bytes()).map_err(|error| Error::stage("write snapshot", error))?;
    Ok(path)
}

fn finish(capture: Result<PathBuf, Error>, stop: Result<(), seismograph_model::recording::Error>) -> Result<PathBuf, Error> {
    match (capture, stop) {
        (Ok(path), Ok(())) => Ok(path),
        (Err(capture), Ok(())) => Err(capture),
        (Ok(path), Err(stop)) => Err(Error::saved_but_stop_failed(&path, stop)),
        (Err(capture), Err(stop)) => Err(capture.with_stop_failure(stop)),
    }
}

fn parse_output_path(value: &str) -> Result<PathBuf, String> {
    let mut path = PathBuf::from(value);
    let Some(file_name) = path.file_name() else {
        return Err("snapshot output must include a file name".into());
    };
    if path.extension() != Some(OsStr::new("seismograph")) {
        let mut file_name = file_name.to_os_string();
        file_name.push(".seismograph");
        path.set_file_name(file_name);
    }
    Ok(path)
}

fn default_file_name(name: &str, process_id: u32, instance_id: &str, timestamp: u128) -> String {
    format!("{}-{process_id}-{instance_id}-{timestamp}.seismograph", sanitize(name))
}

fn sanitize(value: &str) -> String {
    let value: String = value
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '-' | '_') {
                character
            } else {
                '-'
            }
        })
        .collect();
    if value.is_empty() { "seismograph".into() } else { value }
}

#[derive(Debug)]
pub(crate) struct Error {
    message: String,
}

impl Error {
    fn stage(operation: &str, error: impl fmt::Display) -> Self {
        Self {
            message: format!("failed to {operation}: {error}"),
        }
    }

    fn saved_but_stop_failed(path: &Path, stop: impl fmt::Display) -> Self {
        Self {
            message: format!("saved snapshot '{}' but failed to stop recording: {stop}", path.display()),
        }
    }

    fn with_stop_failure(mut self, stop: impl fmt::Display) -> Self {
        write!(&mut self.message, ". Also failed to stop recording: {stop}").expect("writing formatted text to a String cannot fail");
        self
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
    fn default_names_are_stable_and_include_the_capture_timestamp() {
        assert_eq!(
            default_file_name("worker west/europe", 42, "aabb", 123_456),
            "worker-west-europe-42-aabb-123456.seismograph"
        );
        assert_eq!(default_file_name("", 7, "ccdd", 987), "seismograph-7-ccdd-987.seismograph");
    }

    #[test]
    fn output_paths_receive_one_seismograph_extension() {
        assert_eq!(
            parse_output_path("captures/investigation").unwrap(),
            Path::new("captures/investigation.seismograph")
        );
        assert_eq!(
            parse_output_path("investigation.seismograph").unwrap(),
            Path::new("investigation.seismograph")
        );
        assert_eq!(
            parse_output_path("investigation.bin").unwrap(),
            Path::new("investigation.bin.seismograph")
        );
    }

    #[test]
    fn wait_durations_use_explicit_units() {
        assert_eq!("250ms".parse::<WaitDuration>().unwrap().0, Duration::from_millis(250));
        assert_eq!("10s".parse::<WaitDuration>().unwrap().0, Duration::from_secs(10));
        assert_eq!("2m".parse::<WaitDuration>().unwrap().0, Duration::from_mins(2));
        assert_eq!("1h".parse::<WaitDuration>().unwrap().0, Duration::from_hours(1));
        assert_eq!("1.5s".parse::<WaitDuration>().unwrap().0, Duration::from_millis(1_500));
        "-10s".parse::<WaitDuration>().unwrap_err();
        "10".parse::<WaitDuration>().unwrap_err();
    }

    #[test]
    fn stage_failures_name_capture_and_stop_separately() {
        let capture = Error::stage("capture snapshot", "capture unavailable");
        let stop = seismograph_model::recording::Error::ProcessNotFound(42);
        let error = finish(Err(capture), Err(stop)).unwrap_err().to_string();
        assert!(error.contains("failed to capture snapshot: capture unavailable"));
        assert!(error.contains("failed to stop recording: no live Seismograph monitor found for process 42"));
    }
}
