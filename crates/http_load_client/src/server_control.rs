// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Client half of the server's measurement-window control plane.
//!
//! The load client warms up, arms the server's counters, runs its measured phase, then closes the
//! window and folds what the server reported into its own result row. Without this the server's
//! cost has to be sampled externally, which cannot be aligned with the client's measured phase.

use fetch::StatusExt;
use http::Method;
use http::header::CONTENT_LENGTH;
use layered::Service;
use ohno::{AppError, IntoAppError, app_err};
use serde::{Deserialize, Serialize};
use serde_json::from_slice;

use crate::clients::HttpClient;
use crate::url::Url;

const START_PATH: &str = "/control/start";
const END_PATH: &str = "/control/end";

/// What the server spent serving the client's measured phase.
///
/// Field names mirror the server's JSON. `end_working_set_bytes` and `end_private_bytes` are
/// point-in-time readings taken when the window closes. `peak_working_set_bytes` spans the server
/// process's whole lifetime because the platform counter cannot be reset.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct ServerReport {
    pub server_configuration: String,
    pub requests: u64,
    pub duration_secs: f64,
    pub processors: usize,
    pub completion_processors_used: usize,
    pub busiest_completion_processor_pct: f64,
    pub processor_time_secs: f64,
    pub processor_usage_pct: f64,
    pub us_per_req: f64,
    pub cycles: Option<u64>,
    pub cycles_per_req: Option<u64>,

    /// I/O operation shape, populated only on the native transport, whose hyper adapters record
    /// these. Many small operations point at per-operation overhead, few large ones at per-byte
    /// cost such as buffer copying.
    pub reads_per_req: Option<f64>,
    pub bytes_per_read: Option<f64>,
    pub writes_per_req: Option<f64>,
    pub bytes_per_write: Option<f64>,
    pub end_working_set_bytes: u64,
    pub peak_working_set_bytes: u64,
    pub end_private_bytes: u64,
}

/// Drives the server's control endpoints over the same client and protocol as the load itself.
#[derive(Debug)]
pub(crate) struct ServerControl {
    client: HttpClient,
    server: Url,
}

impl ServerControl {
    pub(crate) fn new(client: HttpClient, server: Url) -> Self {
        Self { client, server }
    }

    /// Arms the server's measurement window.
    pub(crate) async fn start(&self) -> Result<(), AppError> {
        let _ack: StartAck = self.call(START_PATH).await?;
        Ok(())
    }

    /// Closes the window and returns what the server spent inside it.
    pub(crate) async fn end(&self) -> Result<ServerReport, AppError> {
        self.call(END_PATH).await
    }

    async fn call<T>(&self, path: &'static str) -> Result<T, AppError>
    where
        T: for<'de> Deserialize<'de> + Send + 'static,
    {
        let url = self.server.with_path(path);

        match &self.client {
            HttpClient::Oxidizer(client) => {
                let response = client
                    .post(url)
                    .fetch_json_ref::<T>()
                    .await?
                    .ensure_success()?;
                let mut body = response.into_body();
                body.read().into_app_err("malformed control response")
            }
            HttpClient::Reqwest(client) => {
                // HTTP.sys rejects an HTTP/1.1 POST that declares no length with 411.
                let request = client
                    .builder(Method::POST, url)
                    .header(CONTENT_LENGTH, "0")
                    .build()?;
                let response = client.execute(request).await?;
                let status = response.status();
                let bytes = response.bytes().await?;

                if !status.is_success() {
                    return Err(app_err!(
                        "control endpoint {path} returned {status}: {}",
                        String::from_utf8_lossy(&bytes)
                    ));
                }

                from_slice(&bytes).into_app_err("malformed control response")
            }
        }
    }
}

/// The server's acknowledgement of an armed window. Its contents are not reported.
#[derive(Debug, Deserialize)]
struct StartAck {
    #[expect(
        dead_code,
        reason = "presence of the field validates the response shape"
    )]
    requests_at_start: u64,
}
