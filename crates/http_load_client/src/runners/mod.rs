// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use crate::ClientType;
use crate::common::Statistics;
use crate::examples::Example;

#[cfg(windows)]
mod arty;
mod options;
mod reqwest;
mod reqwest_on_arty;
mod tokio;

pub use options::{ExecutionMode, RateControl, RunOptions};

pub(crate) fn run(
    example: impl Example,
    options: RunOptions,
) -> Result<Statistics, ohno::AppError> {
    options.validate()?;

    match options.client {
        ClientType::Reqwest => reqwest::run_reqwest(example, options),
        ClientType::FetchWithTokio => tokio::run_tokio(example, options),
        ClientType::ReqwestWithArty => reqwest_on_arty::run_reqwest_on_arty(example, options),
        #[cfg(windows)]
        ClientType::ArtyWithWinHttp => arty::run_arty(example, options),
    }
}

#[cfg(test)]
mod tests {
    use performables::sync::channel as mpsc;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::num::NonZeroUsize;
    use std::thread::{self, JoinHandle};
    use std::time::Duration;

    use super::*;
    use crate::ExampleType;
    use crate::common::{
        ClientSharing, ProtocolVersion, RequestPipeline, ResponseCompression, TaskSpawn,
    };
    use crate::url::Url;

    fn options(rate_control: RateControl) -> RunOptions {
        RunOptions {
            client: ClientType::FetchWithTokio,
            execution_mode: ExecutionMode::RequestsPerTask(1),
            uri: Url::from("http://127.0.0.1:8080"),
            warmup: Duration::ZERO,
            workers: NonZeroUsize::new(2).unwrap(),
            rate_control,
            client_sharing: ClientSharing::Shared,
            protocol: ProtocolVersion::Http2,
            request_pipeline: RequestPipeline::Minimal,
            compression: ResponseCompression::None,
            task_spawn: TaskSpawn::Limited,
            example: ExampleType::HelloWorld,
            scenario_id: String::new(),
            measure_server: false,
        }
    }

    fn start_success_server() -> (Url, JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0_u8; 1024];
            _ = stream.read(&mut request).unwrap();
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nOK")
                .unwrap();
        });
        let uri = format!("http://{address}");

        (Url::from(uri.as_str()), server)
    }

    #[cfg(not(miri))]
    #[test]
    fn arty_runners_complete_loopback_requests_and_shutdown() {
        for client in [ClientType::FetchWithTokio, ClientType::ReqwestWithArty] {
            let (uri, server) = start_success_server();
            let mut options = options(RateControl::MaxConcurrency { per_worker: 1 });
            options.client = client;
            options.uri = uri;
            options.workers = NonZeroUsize::MIN;
            options.protocol = ProtocolVersion::Http1;

            let statistics = run(crate::examples::HelloWorld, options).unwrap();

            assert_eq!(statistics.total, 1);
            assert_eq!(statistics.success, 1);
            assert_eq!(statistics.failure, 0);
            server.join().unwrap();
        }
    }

    #[cfg(not(miri))]
    #[test]
    fn rejected_server_control_start_terminates_the_run() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0_u8; 1024];
            _ = stream.read(&mut request).unwrap();
            stream
                .write_all(
                    b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .unwrap();
        });

        let mut options = options(RateControl::MaxConcurrency { per_worker: 1 });
        options.client = ClientType::Reqwest;
        options.uri = Url::from(format!("http://{address}").as_str());
        options.warmup = Duration::ZERO;
        options.workers = NonZeroUsize::MIN;
        options.protocol = ProtocolVersion::Http1;
        options.measure_server = true;

        let (result_sender, result_receiver) = mpsc::unbounded();
        thread::spawn(move || {
            _ = result_sender.send(run(crate::examples::HelloWorld::default(), options));
        });

        let result = result_receiver
            .recv_timeout(Duration::from_secs(5))
            .expect("a rejected control request must not strand load tasks");
        let error = result.unwrap_err();

        assert!(
            error
                .to_string()
                .contains("control endpoint /control/start")
        );
        server.join().unwrap();
    }
}
