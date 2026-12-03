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
use seismograph_model::recording::{Client, Process, Profile, Recording};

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
    #[command(flatten)]
    pub(crate) profile: ProfileArgs,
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
    #[command(flatten)]
    pub(crate) profile: ProfileArgs,
}

#[derive(Args, Debug, Default, Eq, PartialEq)]
pub(crate) struct ProfileArgs {
    /// Built-in profile to apply when --profile-file is absent. Defaults to full.
    #[arg(long = "profile", value_enum, conflicts_with = "profile_file")]
    pub(crate) preset: Option<ProfileArg>,
    /// JSON recording profile to load.
    #[arg(long, value_name = "PROFILE-FILE", conflicts_with = "preset")]
    pub(crate) profile_file: Option<PathBuf>,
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
            ProfileArg::Full => Self::full(),
            ProfileArg::Allocations => Self::allocations_only(),
            ProfileArg::GeneralEvents => Self::general_events_only(),
            ProfileArg::ArcDereferences => Self::arc_dereferences_only(),
            ProfileArg::RuntimeTasks => Self::runtime_tasks_only(),
            ProfileArg::Io => Self::io_only(),
            ProfileArg::Cache => Self::cache_only(),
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

// #[gamma::skip(fn_value.ok, reason = "the command dispatcher delegates to injected, directly tested lifecycle functions; native process discovery is not a deterministic unit-test fixture")]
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
    let profile = load_profile(&args.profile)?;
    let process = target(client, args.process_id)?;
    let recording = start_recording(&process, profile)?;
    println!("recording started for process {}", recording.process().process_id());
    drop(recording);
    Ok(())
}

fn snapshot(args: &SnapshotArgs, client: &Client) -> Result<(), Error> {
    let process = target(client, args.process_id)?;
    let capture = snapshot_path(&process, args.output.as_deref()).and_then(|path| {
        // #[gamma::skip(try.propagate_to_unwrap, reason = "prepare_output_with injects and asserts directory failures without host filesystem fixtures")]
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

// #[gamma::skip(fn_value.ok, reason = "timed_with injects and verifies sleep and lifecycle behavior without a real clock")]
fn timed(args: &TimedArgs, client: &Client) -> Result<(), Error> {
    timed_with(args, client, std::thread::sleep)
}

fn timed_with(args: &TimedArgs, client: &Client, sleep: impl FnOnce(Duration)) -> Result<(), Error> {
    let profile = load_profile(&args.profile)?;
    let process = target(client, args.process_id)?;
    // #[gamma::skip(try.propagate_to_unwrap, reason = "Without explicit output this only fails when the live system clock predates the Unix epoch; snapshot_path_with tests that injectable error path")]
    let path = snapshot_path(&process, args.output.as_deref())?;
    // #[gamma::skip(try.propagate_to_unwrap, reason = "prepare_output_with injects and asserts directory failures without host filesystem fixtures")]
    prepare_output(&path)?;
    process.stop_recording().map_err(|error| Error::stage("reset recording", error))?;
    let recording = start_recording(&process, profile)?;
    sleep(args.duration.0);
    let capture = capture_to(recording.process(), path);
    let path = finish(capture, recording.stop())?;
    println!("{}", path.display());
    Ok(())
}

fn target(client: &Client, process_id: u32) -> Result<Process, Error> {
    client.target(process_id).map_err(|error| Error::stage("target process", error))
}

fn start_recording(process: &Process, profile: Profile) -> Result<Recording, Error> {
    match process.start_recording(profile) {
        Ok(recording) => Ok(recording),
        Err(error) if error.may_have_started_recording() => {
            // #[gamma::skip(literal.str_to_empty, literal.str_to_xyzzy, reason = "lifecycle tests assert the exact start-stage error; the diff selector cannot associate this private helper")]
            let start = Error::stage("start recording", error);
            match process.stop_recording() {
                Ok(()) => Err(start),
                Err(stop) => Err(start.with_stop_failure(stop)),
            }
        }
        Err(error) => {
            // #[gamma::skip(literal.str_to_empty, literal.str_to_xyzzy, reason = "lifecycle tests assert the exact start-stage error; the diff selector cannot associate this private helper")]
            Err(Error::stage("start recording", error))
        }
    }
}

fn load_profile(args: &ProfileArgs) -> Result<Profile, Error> {
    load_profile_with(args, |path| std::fs::read(path))
}

fn load_profile_with(args: &ProfileArgs, read: impl FnOnce(&Path) -> std::io::Result<Vec<u8>>) -> Result<Profile, Error> {
    let profile: Profile = if let Some(path) = &args.profile_file {
        let bytes = read(path).map_err(|error| Error::profile_file("read", path, error))?;
        serde_json::from_slice(&bytes).map_err(|error| Error::profile_file("parse", path, error))?
    } else {
        args.preset.unwrap_or_default().into()
    };
    profile.validate().map_err(|error| Error::stage("validate profile", error))?;
    Ok(profile)
}

// #[gamma::skip(fn_value.ok, reason = "prepare_output_with injects and asserts directory failures without host filesystem fixtures")]
fn prepare_output(output: &Path) -> Result<(), Error> {
    prepare_output_with(output, |path| std::fs::create_dir_all(path))
}

fn prepare_output_with(output: &Path, create_dir_all: impl FnOnce(&Path) -> std::io::Result<()>) -> Result<(), Error> {
    let Some(parent) = output.parent().filter(|parent| !parent.as_os_str().is_empty()) else {
        return Ok(());
    };
    create_dir_all(parent).map_err(|error| Error::stage("prepare output directory", error))
}

fn snapshot_path(process: &Process, output: Option<&Path>) -> Result<PathBuf, Error> {
    snapshot_path_with(process, output, SystemTime::now)
}

fn snapshot_path_with(process: &Process, output: Option<&Path>, now: impl FnOnce() -> SystemTime) -> Result<PathBuf, Error> {
    if let Some(output) = output {
        return Ok(output.to_owned());
    }
    let timestamp = now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| Error::stage("read system clock", error))?
        .as_nanos();
    Ok(default_file_name(process.name(), process.process_id(), &process.instance_id(), timestamp).into())
}

fn capture_to(process: &Process, path: PathBuf) -> Result<PathBuf, Error> {
    capture_to_with(process, path, |path, bytes| std::fs::write(path, bytes))
}

fn capture_to_with(process: &Process, path: PathBuf, write: impl FnOnce(&Path, &[u8]) -> std::io::Result<()>) -> Result<PathBuf, Error> {
    let snapshot = process
        .capture_snapshot()
        .map_err(|error| Error::stage("capture snapshot", error))?;
    write(&path, snapshot.as_bytes()).map_err(|error| Error::stage("write snapshot", error))?;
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

fn terminal_text(value: &str) -> String {
    value
        .chars()
        .map(|character| if character.is_control() { ' ' } else { character })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::io::Read as _;
    use std::sync::mpsc;
    use std::thread;

    use seismograph_protocol::discovery::Directory;
    use seismograph_protocol::io::MonitorIo;
    use seismograph_protocol::message::{RecordingConfiguration, RecordingPolicy, Request, Response, SnapshotOptions};
    use seismograph_protocol::monitor::{InstanceId, MonitorDescriptor, MonitorEndpoint};
    use seismograph_protocol::transport::Listener;
    use seismograph_protocol::{read_request, write_response};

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
    fn every_cli_profile_maps_to_the_matching_model_profile() {
        for (argument, profile) in [
            (ProfileArg::Full, Profile::full()),
            (ProfileArg::Allocations, Profile::allocations_only()),
            (ProfileArg::GeneralEvents, Profile::general_events_only()),
            (ProfileArg::ArcDereferences, Profile::arc_dereferences_only()),
            (ProfileArg::RuntimeTasks, Profile::runtime_tasks_only()),
            (ProfileArg::Io, Profile::io_only()),
            (ProfileArg::Cache, Profile::cache_only()),
        ] {
            assert_eq!(Profile::from(argument), profile);
        }
    }

    #[test]
    fn profile_files_load_custom_builders_and_report_file_errors() {
        let path = PathBuf::from("runtime-io.json");
        let profile = Profile::default().runtime_tasks(true).io(true).backtraces(true);
        let bytes = serde_json::to_vec(&profile).unwrap();
        assert_eq!(
            load_profile_with(
                &ProfileArgs {
                    preset: None,
                    profile_file: Some(path.clone()),
                },
                |actual| {
                    assert_eq!(actual, path);
                    Ok(bytes)
                },
            )
            .unwrap(),
            profile
        );
        assert_eq!(
            load_profile_with(&ProfileArgs::default(), |_path| panic!("presets do not read files")).unwrap(),
            Profile::full()
        );

        let missing = PathBuf::from("missing.json");
        assert!(
            load_profile_with(
                &ProfileArgs {
                    preset: None,
                    profile_file: Some(missing.clone()),
                },
                |_path| Err(std::io::Error::new(std::io::ErrorKind::NotFound, "missing profile")),
            )
            .unwrap_err()
            .to_string()
            .contains(&format!("failed to read profile file '{}'", missing.display()))
        );
        assert!(
            load_profile_with(
                &ProfileArgs {
                    preset: None,
                    profile_file: Some(path.clone()),
                },
                |_path| Ok(b"not json".to_vec()),
            )
            .unwrap_err()
            .to_string()
            .contains(&format!("failed to parse profile file '{}'", path.display()))
        );
        assert!(
            load_profile_with(
                &ProfileArgs {
                    preset: None,
                    profile_file: Some(path),
                },
                |_path| Ok(br#"{"runtime_tasks":true,"event_capacity_per_thread":65}"#.to_vec()),
            )
            .unwrap_err()
            .to_string()
            .contains("failed to validate profile: invalid recording profile")
        );
        assert!(
            load_profile_with(
                &ProfileArgs {
                    preset: None,
                    profile_file: Some(PathBuf::from("disabled.json")),
                },
                |_path| Ok(b"{}".to_vec()),
            )
            .unwrap_err()
            .to_string()
            .contains("at least one recording category must be enabled")
        );
    }

    #[test]
    fn snapshot_paths_use_explicit_output_or_the_injected_capture_time() {
        let (client, descriptor, listener) = fixture();
        let (requests, worker) = serve(listener, vec![vec![(1, hello(&descriptor, RecordingConfiguration::default()))]]);
        let process = client.target(42).unwrap();
        let explicit = Path::new("capture.seismograph");
        assert_eq!(
            snapshot_path_with(&process, Some(explicit), || panic!("explicit output must not read the clock")).unwrap(),
            explicit
        );
        assert_eq!(
            snapshot_path_with(&process, None, || UNIX_EPOCH + Duration::from_nanos(123_400)).unwrap(),
            Path::new("worker-42-07070707070707070707070707070707-123400.seismograph")
        );
        assert!(
            snapshot_path_with(&process, None, || UNIX_EPOCH - Duration::from_secs(1))
                .unwrap_err()
                .to_string()
                .contains("failed to read system clock")
        );
        requests.recv_timeout(Duration::from_secs(2)).unwrap();
        worker.join().unwrap();
    }

    #[test]
    fn capture_commands_drive_separate_and_timed_lifecycles() {
        let output = test_path("lifecycle");
        let _ = std::fs::remove_dir_all(&output);
        std::fs::create_dir_all(&output).unwrap();
        let full = full_configuration();

        let (client, descriptor, listener) = fixture();
        let (requests, worker) = serve(
            listener,
            vec![
                vec![(1, hello(&descriptor, RecordingConfiguration::default()))],
                vec![
                    (1, hello(&descriptor, RecordingConfiguration::default())),
                    (2, Response::Acknowledged),
                ],
                vec![(1, hello(&descriptor, full))],
            ],
        );
        start(
            &StartArgs {
                process_id: 42,
                profile: ProfileArgs {
                    preset: Some(ProfileArg::Full),
                    profile_file: None,
                },
            },
            &client,
        )
        .unwrap();
        let observed = requests.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(observed.contains(&(2, Request::SetRecording(full))));
        worker.join().unwrap();

        let snapshot_path = output.join("separate.seismograph");
        let (client, descriptor, listener) = fixture();
        let (requests, worker) = serve(
            listener,
            vec![
                vec![(1, hello(&descriptor, full))],
                vec![(1, hello(&descriptor, full)), (2, Response::Snapshot(vec![1, 2, 3]))],
            ],
        );
        snapshot(
            &SnapshotArgs {
                process_id: 42,
                output: Some(snapshot_path.clone()),
                stop: false,
            },
            &client,
        )
        .unwrap();
        assert_eq!(std::fs::read(&snapshot_path).unwrap(), [1, 2, 3]);
        let observed = requests.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(observed.last(), Some(&(2, Request::CaptureSnapshot(SnapshotOptions::default()))));
        assert!(!observed.iter().any(|request| matches!(request, (2, Request::SetRecording(_)))));
        worker.join().unwrap();

        let timed_path = output.join("timed.seismograph");
        let (client, descriptor, listener) = fixture();
        let (requests, worker) = serve(
            listener,
            vec![
                vec![(1, hello(&descriptor, full))],
                vec![(1, hello(&descriptor, full)), (2, Response::Acknowledged)],
                vec![(1, hello(&descriptor, RecordingConfiguration::default()))],
                vec![
                    (1, hello(&descriptor, RecordingConfiguration::default())),
                    (2, Response::Acknowledged),
                ],
                vec![(1, hello(&descriptor, full))],
                vec![(1, hello(&descriptor, full)), (2, Response::Snapshot(vec![4, 5]))],
                vec![(1, hello(&descriptor, full)), (2, Response::Acknowledged)],
                vec![(1, hello(&descriptor, RecordingConfiguration::default()))],
            ],
        );
        let slept = Cell::new(None);
        timed_with(
            &TimedArgs {
                process_id: 42,
                duration: WaitDuration(Duration::from_secs(3)),
                output: Some(timed_path.clone()),
                profile: ProfileArgs {
                    preset: Some(ProfileArg::Full),
                    profile_file: None,
                },
            },
            &client,
            |duration| slept.set(Some(duration)),
        )
        .unwrap();
        assert_eq!(slept.get(), Some(Duration::from_secs(3)));
        assert_eq!(std::fs::read(&timed_path).unwrap(), [4, 5]);
        let observed = requests.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(
            observed
                .iter()
                .filter(|request| matches!(request, (2, Request::SetRecording(_))))
                .count(),
            3
        );
        worker.join().unwrap();
        std::fs::remove_dir_all(output).unwrap();
    }

    #[test]
    fn snapshot_stop_and_stop_command_disable_recording() {
        let output = test_path("stop");
        let _ = std::fs::remove_dir_all(&output);
        std::fs::create_dir_all(&output).unwrap();
        let full = full_configuration();

        let path = output.join("snapshot.seismograph");
        let (client, descriptor, listener) = fixture();
        let (requests, worker) = serve(
            listener,
            vec![
                vec![(1, hello(&descriptor, full))],
                vec![(1, hello(&descriptor, full)), (2, Response::Snapshot(vec![6]))],
                vec![(1, hello(&descriptor, full)), (2, Response::Acknowledged)],
                vec![(1, hello(&descriptor, RecordingConfiguration::default()))],
            ],
        );
        snapshot(
            &SnapshotArgs {
                process_id: 42,
                output: Some(path),
                stop: true,
            },
            &client,
        )
        .unwrap();
        let observed = requests.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(observed.contains(&(2, Request::SetRecording(RecordingConfiguration::default()))));
        worker.join().unwrap();

        let (client, descriptor, listener) = fixture();
        let (requests, worker) = serve(
            listener,
            vec![
                vec![(1, hello(&descriptor, full))],
                vec![(1, hello(&descriptor, full)), (2, Response::Acknowledged)],
                vec![(1, hello(&descriptor, RecordingConfiguration::default()))],
            ],
        );
        stop(&StopArgs { process_id: 42 }, &client).unwrap();
        let observed = requests.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(observed.contains(&(2, Request::SetRecording(RecordingConfiguration::default()))));
        worker.join().unwrap();
        std::fs::remove_dir_all(output).unwrap();
    }

    #[test]
    fn command_failures_name_the_failed_stage_and_still_attempt_requested_stop() {
        let error = start(
            &StartArgs {
                process_id: u32::MAX,
                profile: ProfileArgs {
                    preset: Some(ProfileArg::Full),
                    profile_file: None,
                },
            },
            &Client::with_io(MonitorIo::new_mocked().0),
        )
        .unwrap_err();
        assert!(error.to_string().contains("failed to target process"));

        let output = Path::new("blocked-parent/snapshot.seismograph");
        let error = prepare_output_with(output, |parent| {
            assert_eq!(parent, Path::new("blocked-parent"));
            Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "directory creation denied",
            ))
        })
        .unwrap_err();
        assert!(error.to_string().contains("failed to prepare output directory"));
    }

    #[test]
    #[expect(clippy::too_many_lines, reason = "one table-like test covers every command-stage failure label")]
    fn lifecycle_commands_propagate_profile_target_and_remote_failures() {
        let missing_profile = test_path("missing-profile.json");
        let client = Client::with_io(MonitorIo::new_mocked().0);
        assert!(
            start(
                &StartArgs {
                    process_id: 42,
                    profile: ProfileArgs {
                        preset: None,
                        profile_file: Some(missing_profile.clone()),
                    },
                },
                &client,
            )
            .unwrap_err()
            .to_string()
            .contains("failed to read profile file")
        );
        assert!(
            timed_with(
                &TimedArgs {
                    process_id: 42,
                    duration: WaitDuration(Duration::ZERO),
                    output: None,
                    profile: ProfileArgs {
                        preset: None,
                        profile_file: Some(missing_profile),
                    },
                },
                &client,
                |_duration| panic!("invalid profiles must fail before sleeping"),
            )
            .unwrap_err()
            .to_string()
            .contains("failed to read profile file")
        );

        assert!(
            snapshot(
                &SnapshotArgs {
                    process_id: u32::MAX,
                    output: None,
                    stop: false,
                },
                &client
            )
            .unwrap_err()
            .to_string()
            .contains("failed to target process")
        );
        assert!(
            stop(&StopArgs { process_id: u32::MAX }, &client)
                .unwrap_err()
                .to_string()
                .contains("failed to target process")
        );
        assert!(
            timed_with(
                &TimedArgs {
                    process_id: u32::MAX,
                    duration: WaitDuration(Duration::ZERO),
                    output: None,
                    profile: ProfileArgs::default(),
                },
                &client,
                |_duration| panic!("missing targets must fail before sleeping"),
            )
            .unwrap_err()
            .to_string()
            .contains("failed to target process")
        );

        let (client, descriptor, listener) = fixture();
        let (requests, worker) = serve(
            listener,
            vec![
                vec![(1, hello(&descriptor, RecordingConfiguration::default()))],
                vec![
                    (1, hello(&descriptor, RecordingConfiguration::default())),
                    (2, Response::Error("start denied".into())),
                ],
            ],
        );
        let error = start(
            &StartArgs {
                process_id: 42,
                profile: ProfileArgs::default(),
            },
            &client,
        )
        .unwrap_err();
        assert_eq!(
            error.to_string(),
            "failed to start recording: monitor rejected the request: start denied"
        );
        requests.recv_timeout(Duration::from_secs(2)).unwrap();
        worker.join().unwrap();

        let (client, descriptor, listener) = fixture();
        let (requests, worker) = serve(
            listener,
            vec![
                vec![(1, hello(&descriptor, full_configuration()))],
                vec![
                    (1, hello(&descriptor, full_configuration())),
                    (2, Response::Error("reset denied".into())),
                ],
            ],
        );
        let error = timed_with(
            &TimedArgs {
                process_id: 42,
                duration: WaitDuration(Duration::from_secs(1)),
                output: Some(test_path("timed-reset.seismograph")),
                profile: ProfileArgs::default(),
            },
            &client,
            |_duration| panic!("failed resets must not sleep"),
        )
        .unwrap_err();
        assert_eq!(
            error.to_string(),
            "failed to reset recording: monitor rejected the request: reset denied"
        );
        requests.recv_timeout(Duration::from_secs(2)).unwrap();
        worker.join().unwrap();

        let (client, descriptor, listener) = fixture();
        let (requests, worker) = serve(
            listener,
            vec![
                vec![(1, hello(&descriptor, RecordingConfiguration::default()))],
                vec![
                    (1, hello(&descriptor, RecordingConfiguration::default())),
                    (2, Response::Acknowledged),
                ],
                vec![(1, hello(&descriptor, RecordingConfiguration::default()))],
                vec![
                    (1, hello(&descriptor, RecordingConfiguration::default())),
                    (2, Response::Acknowledged),
                ],
                vec![(1, hello(&descriptor, RecordingConfiguration::default()))],
                vec![
                    (1, hello(&descriptor, RecordingConfiguration::default())),
                    (2, Response::Acknowledged),
                ],
                vec![(1, hello(&descriptor, RecordingConfiguration::default()))],
            ],
        );
        let error = timed_with(
            &TimedArgs {
                process_id: 42,
                duration: WaitDuration(Duration::from_secs(1)),
                output: Some(test_path("timed-unconfirmed.seismograph")),
                profile: ProfileArgs::default(),
            },
            &client,
            |_duration| panic!("unconfirmed starts must be cleaned up before sleeping"),
        )
        .unwrap_err();
        assert!(error.to_string().contains("applied but could not be confirmed"));
        let observed = requests.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(
            observed
                .iter()
                .any(|request| request == &(2, Request::SetRecording(RecordingConfiguration::default())))
        );
        worker.join().unwrap();

        let (client, descriptor, listener) = fixture();
        let (requests, worker) = serve(
            listener,
            vec![
                vec![(1, hello(&descriptor, RecordingConfiguration::default()))],
                vec![
                    (1, hello(&descriptor, RecordingConfiguration::default())),
                    (2, Response::Acknowledged),
                ],
                vec![(1, hello(&descriptor, RecordingConfiguration::default()))],
                vec![
                    (1, hello(&descriptor, RecordingConfiguration::default())),
                    (2, Response::Error("timed start denied".into())),
                ],
            ],
        );
        let error = timed_with(
            &TimedArgs {
                process_id: 42,
                duration: WaitDuration(Duration::from_secs(1)),
                output: Some(test_path("timed-start.seismograph")),
                profile: ProfileArgs::default(),
            },
            &client,
            |_duration| panic!("failed starts must not sleep"),
        )
        .unwrap_err();
        assert_eq!(
            error.to_string(),
            "failed to start recording: monitor rejected the request: timed start denied"
        );
        requests.recv_timeout(Duration::from_secs(2)).unwrap();
        worker.join().unwrap();

        let (client, descriptor, listener) = fixture();
        let (requests, worker) = serve(
            listener,
            vec![
                vec![(1, hello(&descriptor, full_configuration()))],
                vec![
                    (1, hello(&descriptor, full_configuration())),
                    (2, Response::Error("stop denied".into())),
                ],
            ],
        );
        let error = stop(&StopArgs { process_id: 42 }, &client).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("failed to stop recording: monitor rejected the request: stop denied")
        );
        requests.recv_timeout(Duration::from_secs(2)).unwrap();
        worker.join().unwrap();
    }

    #[test]
    fn snapshot_failures_report_capture_write_prepare_and_stop_stages() {
        let full = full_configuration();

        let (client, descriptor, listener) = fixture();
        let (requests, worker) = serve(
            listener,
            vec![
                vec![(1, hello(&descriptor, full))],
                vec![(1, hello(&descriptor, full)), (2, Response::Error("capture denied".into()))],
            ],
        );
        let error = snapshot(
            &SnapshotArgs {
                process_id: 42,
                output: Some(PathBuf::from("capture.seismograph")),
                stop: false,
            },
            &client,
        )
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("failed to capture snapshot: monitor rejected the request: capture denied")
        );
        requests.recv_timeout(Duration::from_secs(2)).unwrap();
        worker.join().unwrap();

        let (client, descriptor, listener) = fixture();
        let (requests, worker) = serve(
            listener,
            vec![
                vec![(1, hello(&descriptor, full))],
                vec![(1, hello(&descriptor, full)), (2, Response::Snapshot(vec![1]))],
            ],
        );
        let process = client.target(42).unwrap();
        let error = capture_to_with(&process, PathBuf::from("write-error.seismograph"), |_path, bytes| {
            assert_eq!(bytes, [1]);
            Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "write denied"))
        })
        .unwrap_err();
        assert!(error.to_string().contains("failed to write snapshot"));
        requests.recv_timeout(Duration::from_secs(2)).unwrap();
        worker.join().unwrap();

        let (client, descriptor, listener) = fixture();
        let (requests, worker) = serve(
            listener,
            vec![
                vec![(1, hello(&descriptor, full))],
                vec![(1, hello(&descriptor, full)), (2, Response::Error("capture denied".into()))],
                vec![(1, hello(&descriptor, full)), (2, Response::Error("stop denied".into()))],
            ],
        );
        let error = snapshot(
            &SnapshotArgs {
                process_id: 42,
                output: Some(PathBuf::from("both.seismograph")),
                stop: true,
            },
            &client,
        )
        .unwrap_err();
        let message = error.to_string();
        assert!(message.contains("failed to capture snapshot"));
        assert!(message.contains("failed to stop recording"));
        requests.recv_timeout(Duration::from_secs(2)).unwrap();
        worker.join().unwrap();

        let (client, descriptor, listener) = fixture();
        let (requests, worker) = serve(
            listener,
            vec![
                vec![(1, hello(&descriptor, RecordingConfiguration::default()))],
                vec![
                    (1, hello(&descriptor, RecordingConfiguration::default())),
                    (2, Response::Acknowledged),
                ],
                vec![(1, hello(&descriptor, RecordingConfiguration::default()))],
                vec![
                    (1, hello(&descriptor, RecordingConfiguration::default())),
                    (2, Response::Acknowledged),
                ],
                vec![(1, hello(&descriptor, full))],
                vec![(1, hello(&descriptor, full)), (2, Response::Error("timed capture denied".into()))],
                vec![(1, hello(&descriptor, full)), (2, Response::Error("timed stop denied".into()))],
            ],
        );
        let error = timed_with(
            &TimedArgs {
                process_id: 42,
                duration: WaitDuration(Duration::ZERO),
                output: Some(PathBuf::from("timed-both.seismograph")),
                profile: ProfileArgs::default(),
            },
            &client,
            |_duration| {},
        )
        .unwrap_err();
        let message = error.to_string();
        assert!(message.contains("failed to capture snapshot"));
        assert!(message.contains("failed to stop recording"));
        requests.recv_timeout(Duration::from_secs(2)).unwrap();
        worker.join().unwrap();
    }

    #[test]
    fn output_validation_and_sanitizing_preserve_the_filename_contract() {
        assert_eq!(parse_output_path("").unwrap_err(), "snapshot output must include a file name");
        assert_eq!(
            parse_output_path(std::path::MAIN_SEPARATOR_STR).unwrap_err(),
            "snapshot output must include a file name"
        );
        assert_eq!(sanitize("worker-name_1"), "worker-name_1");
        assert_eq!(
            Error::stage("start recording", "denied\u{1b}[2J\nretry").to_string(),
            "failed to start recording: denied [2J retry"
        );
    }

    #[test]
    fn stage_failures_name_capture_and_stop_separately() {
        let capture = Error::stage("capture snapshot", "capture unavailable");
        let stop = seismograph_model::recording::Error::ProcessNotFound(42);
        let error = finish(Err(capture), Err(stop)).unwrap_err().to_string();
        assert!(error.contains("failed to capture snapshot: capture unavailable"));
        assert!(error.contains("failed to stop recording: no live Seismograph monitor found for process 42"));
    }

    fn test_path(name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!("capture-unit-{name}-{}", std::process::id()))
    }

    fn fixture() -> (Client, MonitorDescriptor, Listener) {
        let (io, _) = MonitorIo::new_mocked();
        let directory = Directory::current(&io).unwrap();
        let owner = directory.owner().clone();
        let instance_id = InstanceId::from_bytes([7; 16]);
        let descriptor = MonitorDescriptor {
            name: "worker".into(),
            instance: None,
            process_id: 42,
            instance_id,
            endpoint: MonitorEndpoint::for_instance(directory.path(), &owner, 42, instance_id),
            owner,
        };
        io.publish_descriptor(&directory, &descriptor).unwrap();
        let listener = Listener::bind(&io, &descriptor).unwrap();
        (Client::with_io(io), descriptor, listener)
    }

    type Requests = mpsc::Receiver<Vec<(u64, Request)>>;

    fn serve(listener: Listener, conversations: Vec<Vec<(u64, Response)>>) -> (Requests, thread::JoinHandle<()>) {
        let (sender, receiver) = mpsc::channel();
        let worker = thread::spawn(move || {
            let mut requests = Vec::new();
            for conversation in conversations {
                let mut connection = listener.accept().unwrap();
                connection.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
                for (response_id, response) in conversation {
                    let request = read_request(&mut connection).unwrap();
                    requests.push(request);
                    write_response(&mut connection, response_id, &response).unwrap();
                }
                let mut trailing = Vec::new();
                connection.read_to_end(&mut trailing).unwrap();
                assert!(trailing.is_empty());
            }
            sender.send(requests).unwrap();
        });
        (receiver, worker)
    }

    fn hello(descriptor: &MonitorDescriptor, recording: RecordingConfiguration) -> Response {
        Response::Hello {
            instance_id: descriptor.instance_id,
            recording,
        }
    }

    fn full_configuration() -> RecordingConfiguration {
        let enabled = RecordingPolicy {
            enabled: true,
            capture_backtraces: true,
            sampling_one_in: 1,
        };
        RecordingConfiguration {
            allocations: enabled,
            general_events: enabled,
            arc_dereferences: enabled,
            runtime_tasks: enabled,
            io: enabled,
            cache: enabled,
            ..RecordingConfiguration::default()
        }
    }
}
