// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use clap::Args;
use clap::builder::{OsStringValueParser, TypedValueParser as _, ValueParser};
use seismograph_protocol::io::MonitorIo;
use seismograph_protocol::message::SnapshotOptions;
use seismograph_protocol::monitor::MonitorDescriptor;

use super::{Error, control, stop_recording, target};

#[derive(Args, Debug)]
pub(crate) struct SnapshotArgs {
    /// Operating-system process ID with an active Seismograph monitor.
    #[arg(value_name = "PROCESS-ID")]
    pub(crate) process_id: u32,
    /// Snapshot output path. The command adds .seismograph when needed.
    #[arg(short, long, value_name = "SNAPSHOT", value_parser = output_path_parser())]
    pub(crate) output: Option<PathBuf>,
    /// Stops recording after the snapshot write attempt.
    #[arg(long)]
    pub(crate) stop: bool,
}

pub(super) fn run(args: &SnapshotArgs, client: &MonitorIo) -> Result<PathBuf, Error> {
    run_with(args, client, |path| std::fs::create_dir_all(path))
}

fn run_with(args: &SnapshotArgs, client: &MonitorIo, create_dir_all: impl FnOnce(&Path) -> std::io::Result<()>) -> Result<PathBuf, Error> {
    let process = target(client, args.process_id)?;
    let capture = prepare_snapshot_path_with(client, &process, args.output.as_deref(), create_dir_all)
        .and_then(|path| capture_to(client, &process, path));
    if args.stop {
        finish(capture, stop_recording(client, &process))
    } else {
        capture
    }
}

pub(super) fn prepare_snapshot_path_with(
    client: &MonitorIo,
    process: &MonitorDescriptor,
    output: Option<&Path>,
    create_dir_all: impl FnOnce(&Path) -> std::io::Result<()>,
) -> Result<PathBuf, Error> {
    if let Some(output) = output {
        if let Some(parent) = output.parent().filter(|parent| !parent.as_os_str().is_empty()) {
            create_dir_all(parent).map_err(|error| Error::stage("prepare output directory", error))?;
        }
        return Ok(output.to_owned());
    }
    // #[gamma::skip(try.propagate_to_unwrap, reason = "The mock clock starts at the Unix epoch and cannot move backwards")]
    let timestamp = client
        .system_time()
        .duration_since(UNIX_EPOCH)
        // #[gamma::skip(literal.str_to_empty, literal.str_to_xyzzy, reason = "This diagnostic is only emitted for a wall clock before the Unix epoch")]
        .map_err(|error| Error::stage("read system clock", error))?
        .as_nanos();
    Ok(default_file_name(&process.name, process.process_id, &process.instance_id.to_hex(), timestamp).into())
}

pub(super) fn capture_to(client: &MonitorIo, process: &MonitorDescriptor, path: PathBuf) -> Result<PathBuf, Error> {
    let snapshot =
        control::capture_snapshot(client, process, SnapshotOptions::default()).map_err(|error| Error::stage("capture snapshot", error))?;
    client
        .write_snapshot(&path, &snapshot)
        .map_err(|error| Error::stage("write snapshot", error))?;
    Ok(path)
}

pub(super) fn finish(capture: Result<PathBuf, Error>, stop: Result<(), control::Error>) -> Result<PathBuf, Error> {
    match (capture, stop) {
        (Ok(path), Ok(())) => Ok(path),
        (Err(capture), Ok(())) => Err(capture),
        (Ok(path), Err(stop)) => Err(Error::saved_but_stop_failed(&path, stop)),
        (Err(capture), Err(stop)) => Err(capture.with_stop_failure(stop)),
    }
}

pub(super) fn output_path_parser() -> ValueParser {
    ValueParser::new(OsStringValueParser::new().try_map(|value| parse_output_path(&value)))
}

fn parse_output_path(value: &OsStr) -> Result<PathBuf, String> {
    let mut path = PathBuf::from(value);
    let invalid_tail = matches!(
        value
            .as_encoded_bytes()
            .rsplit(|byte| std::path::is_separator(char::from(*byte)))
            .next(),
        Some(b"" | b".")
    );
    let Some(file_name) = (!invalid_tail).then(|| path.file_name()).flatten() else {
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
    format!(
        "{}-{process_id}-{instance_id}-{timestamp}.seismograph",
        control::sanitize_file_name_component(name)
    )
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use seismograph_protocol::io::IoOperation;
    use seismograph_protocol::message::{RecordingConfiguration, Response};

    use super::*;
    use crate::commands::test_support::{fixture, full_configuration, hello, publish_monitor, serve};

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
            parse_output_path(OsStr::new("captures/investigation")).unwrap(),
            Path::new("captures/investigation.seismograph")
        );
        assert_eq!(
            parse_output_path(OsStr::new("investigation.seismograph")).unwrap(),
            Path::new("investigation.seismograph")
        );
        assert_eq!(
            parse_output_path(OsStr::new("investigation.bin")).unwrap(),
            Path::new("investigation.bin.seismograph")
        );
        assert_eq!(
            parse_output_path(OsStr::new("captures/.hidden")).unwrap(),
            Path::new("captures/.hidden.seismograph")
        );
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt as _;

            let raw = OsStr::from_bytes(b"captures/report-\xff");
            assert_eq!(
                parse_output_path(raw).unwrap(),
                PathBuf::from(OsStr::from_bytes(b"captures/report-\xff.seismograph"))
            );
        }
    }

    #[test]
    fn output_path_requires_a_file_name() {
        for invalid in [
            "",
            std::path::MAIN_SEPARATOR_STR,
            "captures/",
            ".",
            "captures/.",
            "..",
            "captures/..",
        ] {
            assert_eq!(
                parse_output_path(OsStr::new(invalid)).unwrap_err(),
                "snapshot output must include a file name",
                "{invalid:?}"
            );
        }
        #[cfg(windows)]
        for invalid in [r"captures\", r"captures\.", r"captures\.."] {
            assert_eq!(
                parse_output_path(OsStr::new(invalid)).unwrap_err(),
                "snapshot output must include a file name",
                "{invalid:?}"
            );
        }
    }

    #[test]
    fn only_generated_snapshot_paths_read_the_clock() {
        let (client, clock) = MonitorIo::new_mocked();
        let (descriptor, _listener) = publish_monitor(&client);
        let explicit = Path::new("capture.seismograph");
        assert_eq!(
            prepare_snapshot_path_with(&client, &descriptor, Some(explicit), |_| Ok(())).unwrap(),
            explicit
        );
        assert!(!clock.operations().contains(&IoOperation::SystemTime));
        clock.advance_time(Duration::from_nanos(123_400));
        assert_eq!(
            prepare_snapshot_path_with(&client, &descriptor, None, |_| Ok(())).unwrap(),
            Path::new("worker-42-07070707070707070707070707070707-123400.seismograph")
        );
    }

    #[test]
    fn saves_snapshot_bytes_without_stopping() {
        let path = Path::new("separate.seismograph");
        let (client, files) = MonitorIo::new_mocked();
        let (descriptor, listener) = publish_monitor(&client);
        let active = hello(&descriptor, full_configuration());
        let (requests, worker) = serve(
            listener,
            vec![vec![(1, active.clone())], vec![(1, active), (2, Response::Snapshot(vec![1, 2, 3]))]],
        );
        run(
            &SnapshotArgs {
                process_id: 42,
                output: Some(path.into()),
                stop: false,
            },
            &client,
        )
        .unwrap();
        assert_eq!(files.file_bytes(path).as_deref(), Some([1, 2, 3].as_slice()));
        let observed = requests.recv_timeout(Duration::from_secs(2)).unwrap();
        insta::assert_debug_snapshot!("capture_snapshot_requests", observed);
        worker.join().unwrap();
    }

    #[test]
    fn stops_after_capture_when_requested() {
        let (client, descriptor, listener) = fixture();
        let active = hello(&descriptor, full_configuration());
        let (requests, worker) = serve(
            listener,
            vec![
                vec![(1, active.clone())],
                vec![(1, active.clone()), (2, Response::Snapshot(vec![6]))],
                vec![(1, active), (2, Response::Acknowledged)],
                vec![(1, hello(&descriptor, RecordingConfiguration::default()))],
            ],
        );
        run(
            &SnapshotArgs {
                process_id: 42,
                output: Some("snapshot.seismograph".into()),
                stop: true,
            },
            &client,
        )
        .unwrap();
        let observed = requests.recv_timeout(Duration::from_secs(2)).unwrap();
        insta::assert_debug_snapshot!("capture_snapshot_stop_requests", observed);
        worker.join().unwrap();
    }

    #[test]
    fn reports_missing_target() {
        let client = MonitorIo::new_mocked().0;
        let error = run(
            &SnapshotArgs {
                process_id: u32::MAX,
                output: None,
                stop: false,
            },
            &client,
        )
        .unwrap_err();
        assert!(error.to_string().contains("failed to target process"));
    }

    #[test]
    fn reports_remote_capture_failure() {
        let (client, descriptor, listener) = fixture();
        let active = hello(&descriptor, full_configuration());
        let (requests, worker) = serve(
            listener,
            vec![
                vec![(1, active.clone())],
                vec![(1, active), (2, Response::Error("capture denied".into()))],
            ],
        );
        let error = run(
            &SnapshotArgs {
                process_id: 42,
                output: Some("capture.seismograph".into()),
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
    }

    #[test]
    fn reports_snapshot_write_failure() {
        let (client, files) = MonitorIo::new_mocked();
        let (descriptor, listener) = publish_monitor(&client);
        files.fail_next(
            IoOperation::WriteSnapshot,
            std::io::Error::new(std::io::ErrorKind::PermissionDenied, "write denied"),
        );
        let active = hello(&descriptor, full_configuration());
        let (requests, worker) = serve(
            listener,
            vec![vec![(1, active.clone())], vec![(1, active), (2, Response::Snapshot(vec![1]))]],
        );
        let error = run(
            &SnapshotArgs {
                process_id: 42,
                output: Some("write-error.seismograph".into()),
                stop: false,
            },
            &client,
        )
        .unwrap_err();
        assert_eq!(error.to_string(), "failed to write snapshot: write denied");
        requests.recv_timeout(Duration::from_secs(2)).unwrap();
        worker.join().unwrap();
    }

    #[test]
    fn reports_both_capture_and_requested_stop_failures() {
        let (client, descriptor, listener) = fixture();
        let active = hello(&descriptor, full_configuration());
        let (requests, worker) = serve(
            listener,
            vec![
                vec![(1, active.clone())],
                vec![(1, active.clone()), (2, Response::Error("capture denied".into()))],
                vec![(1, active), (2, Response::Error("stop denied".into()))],
            ],
        );
        let error = run(
            &SnapshotArgs {
                process_id: 42,
                output: Some("both.seismograph".into()),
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
    }

    #[test]
    fn finish_names_capture_and_stop_failures_separately() {
        let capture = Error::stage("capture snapshot", "capture unavailable");
        let stop = control::Error::ProcessNotFound {
            process_id: 42,
            warnings: Vec::new(),
        };
        let error = finish(Err(capture), Err(stop)).unwrap_err().to_string();
        assert!(error.contains("failed to capture snapshot: capture unavailable"));
        assert!(error.contains("failed to stop recording: no live Seismograph monitor found for process 42"));
    }

    #[test]
    fn prepares_nested_output_directories_and_propagates_failures() {
        let (client, _) = MonitorIo::new_mocked();
        let (descriptor, _listener) = publish_monitor(&client);
        let mut created = None;
        let nested = Path::new("captures/nested/out.seismograph");
        let prepared = prepare_snapshot_path_with(&client, &descriptor, Some(nested), |parent| {
            created = Some(parent.to_path_buf());
            Ok(())
        })
        .unwrap();
        assert_eq!(prepared, nested);
        assert_eq!(created.as_deref(), Some(Path::new("captures/nested")));

        let flat = Path::new("flat.seismograph");
        let prepared = prepare_snapshot_path_with(&client, &descriptor, Some(flat), |_| {
            panic!("parentless output paths must not create directories")
        })
        .unwrap();
        assert_eq!(prepared, flat);

        let error = prepare_snapshot_path_with(&client, &descriptor, Some(nested), |_| {
            Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "mkdir denied"))
        })
        .unwrap_err();
        assert_eq!(error.to_string(), "failed to prepare output directory: mkdir denied");
    }

    #[test]
    fn stops_recording_when_directory_preparation_fails_with_stop_flag() {
        let (client, descriptor, listener) = fixture();
        let active = hello(&descriptor, full_configuration());
        let (requests, worker) = serve(
            listener,
            vec![
                vec![(1, active.clone())],
                vec![(1, active), (2, Response::Acknowledged)],
                vec![(1, hello(&descriptor, RecordingConfiguration::default()))],
            ],
        );
        let error = run_with(
            &SnapshotArgs {
                process_id: 42,
                output: Some(PathBuf::from("captures/blocked.seismograph")),
                stop: true,
            },
            &client,
            |_| Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "mkdir denied")),
        )
        .unwrap_err();
        assert_eq!(error.to_string(), "failed to prepare output directory: mkdir denied");
        let observed = requests.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(observed.iter().any(|(_, request)| {
            matches!(request, seismograph_protocol::message::Request::SetRecording(config) if *config == RecordingConfiguration::default())
        }));
        worker.join().unwrap();
    }
}
