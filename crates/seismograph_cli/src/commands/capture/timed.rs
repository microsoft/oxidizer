// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::Duration;

use clap::Args;
use jiff::fmt::friendly::SpanParser;
use seismograph_protocol::io::MonitorIo;

use super::snapshot::{capture_to, finish, output_path_parser, prepare_snapshot_path_with};
use super::{Error, ProfileArgs, profile, start_timed_recording, stop_recording, target};

#[derive(Args, Debug)]
pub(crate) struct TimedArgs {
    /// Operating-system process ID with an active Seismograph monitor.
    #[arg(value_name = "PROCESS-ID")]
    pub(crate) process_id: u32,
    /// Recording time, such as `250ms`, `10s`, `2m`, or `1h`.
    #[arg(long, value_name = "DURATION")]
    pub(crate) duration: WaitDuration,
    /// Snapshot output path. The command adds .seismograph when needed.
    #[arg(short, long, value_name = "SNAPSHOT", value_parser = output_path_parser())]
    pub(crate) output: Option<PathBuf>,
    #[command(flatten)]
    pub(crate) profile: ProfileArgs,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct WaitDuration(pub(super) Duration);

impl FromStr for WaitDuration {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        SpanParser::new()
            .parse_unsigned_duration(value)
            .map(Self)
            .map_err(|error| error.to_string())
    }
}

pub(super) fn run(args: &TimedArgs, client: &MonitorIo) -> Result<PathBuf, Error> {
    run_with(args, client, |path| std::fs::create_dir_all(path), std::thread::sleep)
}

fn run_with(
    args: &TimedArgs,
    client: &MonitorIo,
    create_dir_all: impl FnOnce(&Path) -> std::io::Result<()>,
    sleep: impl FnOnce(Duration),
) -> Result<PathBuf, Error> {
    let configuration = profile::load(&args.profile)?;
    let process = target(client, args.process_id)?;
    let path = prepare_snapshot_path_with(client, &process, args.output.as_deref(), create_dir_all)?;
    stop_recording(client, &process).map_err(|error| Error::stage("reset recording", error))?;
    start_timed_recording(client, &process, configuration)?;
    sleep(args.duration.0);
    let capture = capture_to(client, &process, path);
    finish(capture, stop_recording(client, &process))
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use seismograph_protocol::message::{RecordingConfiguration, Request, Response};

    use super::*;
    use crate::commands::capture::ProfileArg;
    use crate::commands::test_support::{fixture, full_configuration, hello, publish_monitor, serve};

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
    fn resets_records_waits_captures_and_stops() {
        let path = Path::new("timed.seismograph");
        let (client, files) = MonitorIo::new_mocked();
        let (descriptor, listener) = publish_monitor(&client);
        let active = hello(&descriptor, full_configuration());
        let disabled = hello(&descriptor, RecordingConfiguration::default());
        let (requests, worker) = serve(
            listener,
            vec![
                vec![(1, active.clone())],
                vec![(1, active.clone()), (2, Response::Acknowledged)],
                vec![(1, disabled.clone())],
                vec![(1, disabled.clone()), (2, Response::Acknowledged)],
                vec![(1, active.clone())],
                vec![(1, active.clone()), (2, Response::Snapshot(vec![4, 5]))],
                vec![(1, active), (2, Response::Acknowledged)],
                vec![(1, disabled)],
            ],
        );
        let slept = Cell::new(None);
        run_with(
            &TimedArgs {
                process_id: 42,
                duration: WaitDuration(Duration::from_secs(3)),
                output: Some(path.into()),
                profile: ProfileArgs {
                    preset: Some(ProfileArg::Full),
                    profile_file: None,
                },
            },
            &client,
            |_| Ok(()),
            |duration| slept.set(Some(duration)),
        )
        .unwrap();
        assert_eq!(slept.get(), Some(Duration::from_secs(3)));
        assert_eq!(files.file_bytes(path).as_deref(), Some([4, 5].as_slice()));
        let observed = requests.recv_timeout(Duration::from_secs(2)).unwrap();
        insta::assert_debug_snapshot!("capture_timed_requests", observed);
        worker.join().unwrap();
    }

    #[test]
    fn reports_invalid_profile_target_and_output_directory_before_sleeping() {
        let client = MonitorIo::new_mocked().0;
        let run_error = run(
            &TimedArgs {
                process_id: 0,
                duration: WaitDuration(Duration::ZERO),
                output: None,
                profile: ProfileArgs::default(),
            },
            &client,
        )
        .unwrap_err();
        assert!(run_error.to_string().contains("process ID must be greater than zero"));

        let profile_error = run_with(
            &TimedArgs {
                process_id: 42,
                duration: WaitDuration(Duration::ZERO),
                output: None,
                profile: ProfileArgs {
                    preset: None,
                    profile_file: Some(PathBuf::new()),
                },
            },
            &client,
            |_| panic!("invalid profiles must fail before creating directories"),
            |_| panic!("invalid profiles must fail before sleeping"),
        )
        .unwrap_err();
        assert!(profile_error.to_string().contains("failed to read profile file"));

        let error = run_with(
            &TimedArgs {
                process_id: u32::MAX,
                duration: WaitDuration(Duration::ZERO),
                output: None,
                profile: ProfileArgs::default(),
            },
            &client,
            |_| panic!("missing targets must fail before creating directories"),
            |_| panic!("missing targets must fail before sleeping"),
        )
        .unwrap_err();
        assert!(error.to_string().contains("failed to target process"));

        let (client, descriptor, listener) = fixture();
        let active = hello(&descriptor, full_configuration());
        let (requests, worker) = serve(listener, vec![vec![(1, active)]]);
        let dir_error = run_with(
            &TimedArgs {
                process_id: 42,
                duration: WaitDuration(Duration::from_secs(1)),
                output: Some(PathBuf::from("captures/blocked.seismograph")),
                profile: ProfileArgs::default(),
            },
            &client,
            |_| Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "mkdir denied")),
            |_| panic!("directory failures must fail before sleeping"),
        )
        .unwrap_err();
        assert_eq!(dir_error.to_string(), "failed to prepare output directory: mkdir denied");
        requests.recv_timeout(Duration::from_secs(2)).unwrap();
        worker.join().unwrap();
    }

    #[test]
    fn does_not_start_after_a_failed_reset() {
        let (client, descriptor, listener) = fixture();
        let active = hello(&descriptor, full_configuration());
        let (requests, worker) = serve(
            listener,
            vec![
                vec![(1, active.clone())],
                vec![(1, active), (2, Response::Error("reset denied".into()))],
            ],
        );
        let error = run_with(
            &TimedArgs {
                process_id: 42,
                duration: WaitDuration(Duration::from_secs(1)),
                output: Some("timed-reset.seismograph".into()),
                profile: ProfileArgs::default(),
            },
            &client,
            |_| Ok(()),
            |_| panic!("failed resets must not sleep"),
        )
        .unwrap_err();
        assert_eq!(
            error.to_string(),
            "failed to reset recording: monitor rejected the request: reset denied"
        );
        requests.recv_timeout(Duration::from_secs(2)).unwrap();
        worker.join().unwrap();
    }

    #[test]
    fn stops_an_unconfirmed_recording_before_sleeping() {
        let (client, descriptor, listener) = fixture();
        let disabled = hello(&descriptor, RecordingConfiguration::default());
        let (requests, worker) = serve(
            listener,
            vec![
                vec![(1, disabled.clone())],
                vec![(1, disabled.clone()), (2, Response::Acknowledged)],
                vec![(1, disabled.clone())],
                vec![(1, disabled.clone()), (2, Response::Acknowledged)],
                vec![(1, disabled.clone())],
                vec![(1, disabled.clone()), (2, Response::Acknowledged)],
                vec![(1, disabled)],
            ],
        );
        let error = run_with(
            &TimedArgs {
                process_id: 42,
                duration: WaitDuration(Duration::from_secs(1)),
                output: Some("timed-unconfirmed.seismograph".into()),
                profile: ProfileArgs::default(),
            },
            &client,
            |_| Ok(()),
            |_| panic!("unconfirmed starts must be cleaned up before sleeping"),
        )
        .unwrap_err();
        assert!(error.to_string().contains("recording state could not be confirmed"));
        let observed = requests.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(
            observed
                .into_iter()
                .filter_map(|(_, request)| match request {
                    Request::SetRecording(config) => Some(config),
                    _ => None,
                })
                .collect::<Vec<_>>(),
            [
                RecordingConfiguration::default(),
                full_configuration(),
                RecordingConfiguration::default()
            ],
        );
        worker.join().unwrap();

        let (client, descriptor, listener) = fixture();
        let disabled = hello(&descriptor, RecordingConfiguration::default());
        let (requests, worker) = serve(
            listener,
            vec![
                vec![(1, disabled.clone())],
                vec![(1, disabled.clone()), (2, Response::Acknowledged)],
                vec![(1, disabled.clone())],
                vec![(1, disabled.clone()), (2, Response::Acknowledged)],
                vec![(1, disabled.clone())],
                vec![(1, disabled), (2, Response::Error("cleanup stop denied".into()))],
            ],
        );
        let error = run_with(
            &TimedArgs {
                process_id: 42,
                duration: WaitDuration(Duration::from_secs(1)),
                output: Some("timed-unconfirmed-stop-fail.seismograph".into()),
                profile: ProfileArgs::default(),
            },
            &client,
            |_| Ok(()),
            |_| panic!("unconfirmed starts must be cleaned up before sleeping"),
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("recording state could not be confirmed"));
        assert!(error.contains("Also failed to stop recording: monitor rejected the request: cleanup stop denied"));
        requests.recv_timeout(Duration::from_secs(2)).unwrap();
        worker.join().unwrap();
    }

    #[test]
    fn does_not_sleep_after_a_rejected_start() {
        let (client, descriptor, listener) = fixture();
        let disabled = hello(&descriptor, RecordingConfiguration::default());
        let (requests, worker) = serve(
            listener,
            vec![
                vec![(1, disabled.clone())],
                vec![(1, disabled.clone()), (2, Response::Acknowledged)],
                vec![(1, disabled.clone())],
                vec![(1, disabled), (2, Response::Error("timed start denied".into()))],
            ],
        );
        let error = run_with(
            &TimedArgs {
                process_id: 42,
                duration: WaitDuration(Duration::from_secs(1)),
                output: Some("timed-start.seismograph".into()),
                profile: ProfileArgs::default(),
            },
            &client,
            |_| Ok(()),
            |_| panic!("failed starts must not sleep"),
        )
        .unwrap_err();
        assert_eq!(
            error.to_string(),
            "failed to start recording: monitor rejected the request: timed start denied"
        );
        requests.recv_timeout(Duration::from_secs(2)).unwrap();
        worker.join().unwrap();
    }

    #[test]
    fn reports_both_capture_and_stop_failures() {
        let (client, descriptor, listener) = fixture();
        let disabled = hello(&descriptor, RecordingConfiguration::default());
        let active = hello(&descriptor, full_configuration());
        let (requests, worker) = serve(
            listener,
            vec![
                vec![(1, disabled.clone())],
                vec![(1, disabled.clone()), (2, Response::Acknowledged)],
                vec![(1, disabled.clone())],
                vec![(1, disabled), (2, Response::Acknowledged)],
                vec![(1, active.clone())],
                vec![(1, active.clone()), (2, Response::Error("timed capture denied".into()))],
                vec![(1, active), (2, Response::Error("timed stop denied".into()))],
            ],
        );
        let error = run_with(
            &TimedArgs {
                process_id: 42,
                duration: WaitDuration(Duration::ZERO),
                output: Some("timed-both.seismograph".into()),
                profile: ProfileArgs::default(),
            },
            &client,
            |_| Ok(()),
            |_| {},
        )
        .unwrap_err();
        let message = error.to_string();
        assert!(message.contains("failed to capture snapshot"));
        assert!(message.contains("failed to stop recording"));
        requests.recv_timeout(Duration::from_secs(2)).unwrap();
        worker.join().unwrap();
    }
}
