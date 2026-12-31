// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Downstream dependency calls made while serving a request.
//!
//! This scenario measures a handler that waits for HTTP responses before replying. It complements
//! the compute-only scenarios by keeping requests in flight while downstream I/O is outstanding.
//! Sequential mode models a chain in which each result is needed before the next call can start,
//! such as resolving an identifier before fetching its record. Parallel mode models independent
//! lookups whose results are combined into one response.
//!
//! The downstream endpoint is just another instance of this server, so a run needs two processes
//! and the dependency's own cost stays out of the measured process.

use performables::sync::once::OnceLock;
use std::fmt::{Display, Formatter};
use std::io::Write;
use std::str::FromStr;
use std::time::Instant;

use axum::http::StatusCode;
use fetch::StatusExt;
use futures::future::try_join_all;
use serde::Serialize;
use thread_aware::ThreadAware;

use crate::workload::{Reply, json_reply, text_reply};

/// How the calls for one request relate to each other.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, ThreadAware)]
#[serde(rename_all = "lowercase")]
pub(crate) enum DependencyMode {
    /// Runs calls sequentially.
    ///
    /// Each call starts after the previous response, representing a dependency chain whose
    /// latencies add up.
    #[default]
    Sequential,

    /// Runs calls concurrently.
    ///
    /// All calls start together and the handler awaits every result, representing independent
    /// lookups whose latency is determined by the slowest response.
    Parallel,
}

impl FromStr for DependencyMode {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.to_lowercase().as_str() {
            "sequential" => Ok(Self::Sequential),
            "parallel" => Ok(Self::Parallel),
            other => Err(format!("unrecognized dependency mode: {other}")),
        }
    }
}

impl Display for DependencyMode {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Sequential => write!(f, "sequential"),
            Self::Parallel => write!(f, "parallel"),
        }
    }
}

/// The downstream service a request calls while it is being served.
///
/// Relocated onto each core rather than shared across them: `HttpClient` is `ThreadAware` and
/// relocates its own transport pipeline, so every core issues downstream calls through its own
/// pipeline instead of one built on whichever core constructed the client first.
#[derive(Debug, Clone, ThreadAware)]
pub(crate) struct Dependency {
    client: fetch::HttpClient,
    url: String,
    calls: usize,
    mode: DependencyMode,
}

impl Dependency {
    /// Builds a caller for the given downstream endpoint.
    ///
    /// The client is supplied rather than constructed here because it must be built on whichever
    /// runtime is serving: `fetch` has both an Arty and a Tokio backend, and using the one
    /// that matches keeps the downstream call off any compatibility layer. A client bridged onto
    /// the wrong runtime would wake across threads for every downstream I/O event and charge the
    /// serving layer for it, which is the measurement error this scenario exists to avoid.
    ///
    /// One client is shared by every request so the connection pool behaves as a real service's
    /// would; a client per request would measure connection establishment instead.
    pub(crate) fn new(
        client: fetch::HttpClient,
        url: String,
        calls: usize,
        mode: DependencyMode,
    ) -> Self {
        Self {
            client,
            url,
            calls,
            mode,
        }
    }

    /// Issues this request's downstream calls and reports what they cost.
    async fn call(&self) -> Result<DependencyOutcome, ohno::AppError> {
        let started = Instant::now();

        let mut bytes = 0_usize;

        match self.mode {
            DependencyMode::Sequential => {
                for _ in 0..self.calls {
                    bytes = bytes.saturating_add(self.call_once().await?);
                }
            }
            DependencyMode::Parallel => {
                let calls = (0..self.calls).map(|_| self.call_once());

                for call_bytes in try_join_all(calls).await? {
                    bytes = bytes.saturating_add(call_bytes);
                }
            }
        }

        Ok(DependencyOutcome {
            calls: self.calls,
            mode: self.mode,
            downstream_bytes: bytes,
            downstream_micros: started.elapsed().as_micros(),
        })
    }

    /// One downstream call, reporting the size of the body it returned.
    async fn call_once(&self) -> Result<usize, ohno::AppError> {
        let response = self
            .client
            .get(self.url.as_str())
            .fetch_bytes()
            .await?
            .ensure_success()?;

        Ok(response.into_body().len())
    }
}

/// What the handler reports back about the work it delegated.
#[derive(Debug, Serialize)]
struct DependencyOutcome {
    calls: usize,
    mode: DependencyMode,
    downstream_bytes: usize,
    downstream_micros: u128,
}

/// Serves a request by calling the configured downstream service.
///
/// Without `--dependency` the scenario returns `503 Service Unavailable` rather than an immediate
/// success that could be mistaken for a fast dependency.
pub(crate) async fn reply(dependency: Option<&Dependency>) -> Reply {
    let Some(dependency) = dependency else {
        return text_reply(
            StatusCode::SERVICE_UNAVAILABLE,
            "no downstream service configured; start the server with --dependency <url>",
        );
    };

    match dependency.call().await {
        Ok(outcome) => json_reply(StatusCode::OK, &outcome),
        Err(error) => {
            // Report only the first repeated downstream failure to keep stderr bounded. The load
            // client receives the status code for every failed request.
            static REPORTED: OnceLock<()> = OnceLock::new();
            REPORTED.get_or_init(|| {
                let mut stderr = std::io::stderr().lock();
                _ = writeln!(stderr, "downstream call failed: {error}");
            });

            text_reply(
                StatusCode::BAD_GATEWAY,
                format!("downstream call failed: {error}"),
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mode_round_trips_through_its_text_form() {
        for mode in [DependencyMode::Sequential, DependencyMode::Parallel] {
            let parsed: DependencyMode = mode.to_string().parse().unwrap();

            assert_eq!(parsed, mode);
        }
    }

    #[test]
    fn mode_parsing_ignores_case() {
        assert_eq!(
            "PARALLEL".parse::<DependencyMode>().unwrap(),
            DependencyMode::Parallel
        );
    }

    #[test]
    fn unknown_mode_is_rejected() {
        let error = "diagonal".parse::<DependencyMode>().unwrap_err();

        assert!(error.contains("diagonal"), "{error}");
    }
}
