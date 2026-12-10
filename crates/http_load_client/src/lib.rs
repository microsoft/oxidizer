// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![allow(
    clippy::unwrap_used,
    reason = "Load-testing code uses unwrap to fail immediately when setup or execution fails"
)]
#![allow(
    missing_docs,
    reason = "This unpublished harness exposes wiring types only to its own executable and tests"
)]

//! Library powering the HTTP load-testing client.
//!
//! Runtime selectors include `fetch-with-tokio`, `reqwest-with-arty`, and
//! `reqwest`. On Windows, `arty-with-winhttp` selects `WinHTTP` on Arty.

#![cfg_attr(coverage_nightly, feature(coverage_attribute))]
#![allow(
    arithmetic_overflow,
    clippy::cast_precision_loss,
    clippy::arithmetic_side_effects,
    clippy::use_debug,
    reason = "this is a test program"
)]
#![cfg_attr(
    not(windows),
    allow(
        dead_code,
        unused_variables,
        reason = "Parts of logic are only functional on Windows"
    )
)]

#[cfg(test)]
testing_aids::init_tracing!();

use std::str::FromStr;

use crate::examples::{HelloWorld, RequestResponse, RequestResponseStreaming};

pub(crate) mod clients;
pub(crate) mod common;
pub mod csv;
pub(crate) mod examples;
pub mod fmt;
pub mod latency;
pub mod metrics;
pub use metrics::Summary;
pub(crate) mod process_cycles;
pub(crate) mod resources;
pub(crate) mod runners;
pub(crate) mod scheduler;
pub(crate) mod server_control;
pub(crate) mod url;
pub use common::{
    ClientSharing, ProtocolVersion, RequestPipeline, ResponseCompression, Statistics, TaskSpawn,
};
pub use examples::ExampleType;
pub use latency::LatencyHistogram;
pub use runners::{ExecutionMode, RateControl, RunOptions};
pub use server_control::ServerReport;
pub use url::Url;

#[derive(Debug, Default, Clone, Copy, strum::Display)]
pub enum ClientType {
    /// SDK HTTP client on Tokio.
    #[default]
    FetchWithTokio,
    /// `WinHTTP` transport on Arty.
    #[cfg(windows)]
    ArtyWithWinHttp,
    /// Reqwest on Tokio.
    Reqwest,
    /// Reqwest on Arty.
    ReqwestWithArty,
}

impl FromStr for ClientType {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "fetch-with-tokio" | "fetch-tokio" | "fetch" => Ok(Self::FetchWithTokio),
            #[cfg(windows)]
            "arty-with-winhttp" | "arty-winhttp" | "fetch-winhttp" => Ok(Self::ArtyWithWinHttp),
            "reqwest" => Ok(Self::Reqwest),
            "reqwest-with-arty" | "reqwest-arty" => Ok(Self::ReqwestWithArty),
            _ => Err(format!("unknown mode: {s}")),
        }
    }
}

impl ClientType {
    fn supports_http3(self) -> bool {
        match self {
            #[cfg(windows)]
            Self::ArtyWithWinHttp => true,
            Self::FetchWithTokio | Self::Reqwest | Self::ReqwestWithArty => false,
        }
    }
}

/// Runs a load test scenario with the given example type and options.
///
/// # Errors
///
/// Returns an error when the options, transport setup, server control, or workload requests fail.
pub fn run_load_test(options: RunOptions) -> Result<Statistics, ohno::AppError> {
    validate_client_options(&options)?;

    match options.example {
        ExampleType::HelloWorld => runners::run(HelloWorld::default(), options),
        ExampleType::RequestResponse => runners::run(RequestResponse::default(), options),
        ExampleType::RequestResponseStreaming => {
            runners::run(RequestResponseStreaming::default(), options)
        }
        ExampleType::Json => runners::run(examples::Json::default(), options),
        ExampleType::JsonTransform => runners::run(examples::JsonTransform::default(), options),
        ExampleType::Alloc => runners::run(examples::Alloc::default(), options),
        ExampleType::Fanout => runners::run(examples::Fanout::default(), options),
        ExampleType::Dependency => runners::run(examples::Dependency::default(), options),
        ExampleType::TechempowerJson => runners::run(examples::TechempowerJson::default(), options),
    }
}

fn validate_client_options(options: &RunOptions) -> Result<(), ohno::AppError> {
    if options.protocol == ProtocolVersion::Http3 && !options.client.supports_http3() {
        ohno::bail!("{} does not support HTTP/3", options.client);
    }

    if options.protocol == ProtocolVersion::Http3 && !options.uri.is_https() {
        ohno::bail!("HTTP/3 requires an HTTPS server");
    }

    #[cfg(windows)]
    if matches!(options.client, ClientType::ArtyWithWinHttp)
        && options.compression != ResponseCompression::None
    {
        ohno::bail!(
            "WinHTTP compression is transport-controlled; use --compression none (reported as \
             native)"
        );
    }

    #[cfg(windows)]
    if matches!(options.client, ClientType::ArtyWithWinHttp)
        && options.protocol == ProtocolVersion::Http2
        && !options.uri.is_https()
    {
        ohno::bail!("WinHTTP requires an HTTPS server for HTTP/2 because it does not support h2c");
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_selectors_name_the_runtime_they_use() {
        assert!(matches!(
            "fetch-with-tokio".parse::<ClientType>().unwrap(),
            ClientType::FetchWithTokio
        ));
        assert!(matches!(
            "reqwest-with-arty".parse::<ClientType>().unwrap(),
            ClientType::ReqwestWithArty
        ));
        assert_eq!(ClientType::FetchWithTokio.to_string(), "FetchWithTokio");
        assert_eq!(ClientType::ReqwestWithArty.to_string(), "ReqwestWithArty");
    }

    #[cfg(windows)]
    #[test]
    fn winhttp_selector_names_its_arty_host() {
        assert!(matches!(
            "arty-with-winhttp".parse::<ClientType>().unwrap(),
            ClientType::ArtyWithWinHttp
        ));
        assert_eq!(ClientType::ArtyWithWinHttp.to_string(), "ArtyWithWinHttp");
    }

    #[test]
    fn obsolete_runtime_selectors_are_rejected() {
        for selector in [
            "oxidizer",
            "ox",
            "reqwest-with-oxidizer",
            "reqwest-ox",
            "oxidizer-with-tokio",
            "oxidizer-with-winhttp",
            "arty",
            "volley",
        ] {
            assert!(selector.parse::<ClientType>().is_err(), "{selector}");
        }
    }
}
