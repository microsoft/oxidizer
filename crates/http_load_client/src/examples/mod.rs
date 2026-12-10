// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::fmt::Display;
use std::str::FromStr;
use std::time::Duration;

use ohno::AppError;

mod alloc;
mod dependency;
mod execution;
mod fanout;
mod hello_world;
mod json;
mod json_transform;
mod request_response;
mod support;
mod techempower_json;

pub(crate) use alloc::Alloc;

pub(crate) use dependency::Dependency;
pub(crate) use fanout::Fanout;
pub(crate) use hello_world::HelloWorld;
pub(crate) use json::Json;
pub(crate) use json_transform::JsonTransform;
pub(crate) use request_response::{RequestResponse, RequestResponseStreaming};
pub(crate) use techempower_json::TechempowerJson;

use crate::clients::HttpClient;
use crate::common::{ExampleContext, Statistics};
use crate::runners::ExecutionMode;
use crate::url::Url;

#[derive(Debug, Clone, Copy)]
pub enum ExampleType {
    HelloWorld,
    RequestResponse,
    RequestResponseStreaming,
    Json,
    JsonTransform,
    Alloc,
    Fanout,
    Dependency,
    TechempowerJson,
}

impl FromStr for ExampleType {
    type Err = &'static str;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "HelloWorld" | "hello-world" => Ok(Self::HelloWorld),
            "RequestResponse" | "request-response" => Ok(Self::RequestResponse),
            "RequestResponseStreaming" | "request-response-streaming" => {
                Ok(Self::RequestResponseStreaming)
            }
            "Json" | "json" => Ok(Self::Json),
            "JsonTransform" | "json-transform" => Ok(Self::JsonTransform),
            "Alloc" | "alloc" => Ok(Self::Alloc),
            "Fanout" | "fanout" => Ok(Self::Fanout),
            "Dependency" | "dependency" => Ok(Self::Dependency),
            "TechempowerJson" | "techempower-json" => Ok(Self::TechempowerJson),
            _ => Err("unrecognized scenario"),
        }
    }
}

impl Display for ExampleType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::HelloWorld => write!(f, "hello-world"),
            Self::RequestResponse => write!(f, "request-response"),
            Self::RequestResponseStreaming => write!(f, "request-response-streaming"),
            Self::Json => write!(f, "json"),
            Self::JsonTransform => write!(f, "json-transform"),
            Self::Alloc => write!(f, "alloc"),
            Self::Fanout => write!(f, "fanout"),
            Self::Dependency => write!(f, "dependency"),
            Self::TechempowerJson => write!(f, "techempower-json"),
        }
    }
}

/// The behavior of an example.
pub(crate) trait Example: Send + Sync + Clone + 'static {
    type Config: Clone + Send;

    // Return the example path that should be appended to the base URL
    fn path(&self) -> &'static str;

    fn config(&self) -> Self::Config;

    /// Executes a single run of the example.
    ///
    /// This function is called in a loop to run example for a particular scenario.
    fn run(
        client: HttpClient,
        config: Self::Config,
        url: Url,
        context: ExampleContext,
    ) -> impl Future<Output = Result<(), AppError>> + Send;

    fn run_measured(
        &self,
        client: &HttpClient,
        server: &Url,
        execution_mode: ExecutionMode,
        context: &ExampleContext,
        statistics: Statistics,
    ) -> impl Future<Output = Result<Statistics, AppError>> + Send {
        execution::run_measured(self, client, server, execution_mode, context, statistics)
    }

    fn run_warmup(
        &self,
        client: &HttpClient,
        server: &Url,
        target_duration: Duration,
        context: &ExampleContext,
    ) -> impl Future<Output = Result<(), AppError>> + Send {
        execution::run_warmup(self, client, server, target_duration, context)
    }
}
