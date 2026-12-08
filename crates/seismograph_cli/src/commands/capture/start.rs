// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use clap::Args;
use seismograph_protocol::io::MonitorIo;

use super::{Error, ProfileArgs, profile, start_recording, target};

#[derive(Args, Debug)]
pub(crate) struct StartArgs {
    /// Operating-system process ID with an active Seismograph monitor.
    #[arg(value_name = "PROCESS-ID")]
    pub(crate) process_id: u32,
    #[command(flatten)]
    pub(crate) profile: ProfileArgs,
}

pub(super) fn run(args: &StartArgs, client: &MonitorIo) -> Result<(), Error> {
    let configuration = profile::load(&args.profile)?;
    let process = target(client, args.process_id)?;
    start_recording(client, &process, configuration)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use seismograph_protocol::message::{RecordingConfiguration, Response};

    use super::*;
    use crate::commands::capture::ProfileArg;
    use crate::commands::test_support::{fixture, full_configuration, hello, serve};

    #[test]
    fn start_names_target_failures() {
        let profile_error = run(
            &StartArgs {
                process_id: 42,
                profile: ProfileArgs {
                    preset: None,
                    profile_file: Some(std::path::PathBuf::new()),
                },
            },
            &MonitorIo::new_mocked().0,
        )
        .unwrap_err();
        assert!(profile_error.to_string().contains("failed to read profile file"));

        let error = run(
            &StartArgs {
                process_id: u32::MAX,
                profile: ProfileArgs {
                    preset: Some(ProfileArg::Full),
                    profile_file: None,
                },
            },
            &MonitorIo::new_mocked().0,
        )
        .unwrap_err();
        assert!(error.to_string().contains("failed to target process"));
    }

    #[test]
    fn starts_recording_and_leaves_it_active() {
        let (client, descriptor, listener) = fixture();
        let disabled = hello(&descriptor, RecordingConfiguration::default());
        let (requests, worker) = serve(
            listener,
            vec![
                vec![(1, disabled.clone())],
                vec![(1, disabled), (2, Response::Acknowledged)],
                vec![(1, hello(&descriptor, full_configuration()))],
            ],
        );
        run(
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
        insta::assert_debug_snapshot!("capture_start_requests", observed);
        worker.join().unwrap();
    }

    #[test]
    fn rejected_start_preserves_the_remote_error() {
        let (client, descriptor, listener) = fixture();
        let disabled = hello(&descriptor, RecordingConfiguration::default());
        let (requests, worker) = serve(
            listener,
            vec![
                vec![(1, disabled.clone())],
                vec![(1, disabled), (2, Response::Error("start denied".into()))],
            ],
        );
        let error = run(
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
    }

    #[test]
    fn unconfirmed_start_reports_unknown_state_without_stopping_recording() {
        let (client, descriptor, listener) = fixture();
        let active = hello(&descriptor, full_configuration());
        let (requests, worker) = serve(
            listener,
            vec![vec![(1, active.clone())], vec![(1, active), (3, Response::Acknowledged)]],
        );
        let error = run(
            &StartArgs {
                process_id: 42,
                profile: ProfileArgs::default(),
            },
            &client,
        )
        .unwrap_err();
        assert!(error.to_string().contains("recording state could not be confirmed"));
        let observed = requests.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(
            observed
                .into_iter()
                .filter(|(_, request)| matches!(request, seismograph_protocol::message::Request::SetRecording(_)))
                .count(),
            1
        );
        worker.join().unwrap();
    }
}
