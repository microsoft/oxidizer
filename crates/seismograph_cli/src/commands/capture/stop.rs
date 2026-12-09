// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use clap::Args;
use seismograph_protocol::io::MonitorIo;

use super::{Error, stop_recording, target};

#[derive(Args, Debug)]
pub(crate) struct StopArgs {
    /// Operating-system process ID with an active Seismograph monitor.
    #[arg(value_name = "PROCESS-ID")]
    pub(crate) process_id: u32,
}

pub(super) fn run(args: &StopArgs, client: &MonitorIo) -> Result<(), Error> {
    let process = target(client, args.process_id)?;
    stop_recording(client, &process).map_err(|error| Error::stage("stop recording", error))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use seismograph_protocol::message::{RecordingConfiguration, Response};

    use super::*;
    use crate::commands::test_support::{fixture, full_configuration, hello, serve};

    #[test]
    fn stops_every_category() {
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
        run(&StopArgs { process_id: 42 }, &client).unwrap();
        let observed = requests.recv_timeout(Duration::from_secs(2)).unwrap();
        insta::assert_debug_snapshot!("capture_stop_requests", observed);
        worker.join().unwrap();
    }

    #[test]
    fn reports_missing_target() {
        let client = MonitorIo::new_mocked().0;
        let error = run(&StopArgs { process_id: u32::MAX }, &client).unwrap_err();
        assert!(error.to_string().contains("failed to target process"));
    }

    #[test]
    fn rejected_stop_preserves_the_remote_error() {
        let (client, descriptor, listener) = fixture();
        let active = hello(&descriptor, full_configuration());
        let (requests, worker) = serve(
            listener,
            vec![
                vec![(1, active.clone())],
                vec![(1, active), (2, Response::Error("stop denied".into()))],
            ],
        );
        let error = run(&StopArgs { process_id: 42 }, &client).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("failed to stop recording: monitor rejected the request: stop denied")
        );
        requests.recv_timeout(Duration::from_secs(2)).unwrap();
        worker.join().unwrap();
    }
}
