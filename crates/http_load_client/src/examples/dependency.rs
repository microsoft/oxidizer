// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! The downstream dependency scenario.
//!
//! A bare `GET` whose handler cannot answer on its own: the server calls another service and waits
//! for it before replying. End-to-end latency includes the downstream response. Server resource
//! measurements exclude the downstream process itself, isolating what the measured serving layer
//! spends while requests wait for and process those responses.
//!
//! The server must be started with `--dependency <url>`, and the scenario reports failures rather
//! than succeeding instantly if it was not.

use ohno::AppError;

use crate::clients::HttpClient;
use crate::common::ExampleContext;
use crate::examples::Example;
use crate::examples::support::get_and_drain;
use crate::url::Url;

#[derive(Debug, Clone, Default)]
#[non_exhaustive]
pub(crate) struct Dependency;

impl Example for Dependency {
    type Config = ();

    fn config(&self) -> Self::Config {}

    fn path(&self) -> &'static str {
        "/dependency"
    }

    async fn run(
        client: HttpClient,
        _config: Self::Config,
        url: Url,
        _context: ExampleContext,
    ) -> Result<(), AppError> {
        get_and_drain(client, url, "is the server running with --dependency?").await
    }
}
