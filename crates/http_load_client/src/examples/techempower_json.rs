// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! The `TechEmpower` "JSON serialization" scenario.
//!
//! A bare `GET` that reads a small JSON response, matching the shape of `TechEmpower` test type 1:
//! no request body and no request headers beyond what the client sends by default. Measured
//! latency includes client request construction, transport, routing and response generation.

use crate::clients::HttpClient;
use crate::common::ExampleContext;
use crate::examples::Example;
use crate::examples::support::get_and_drain;
use crate::url::Url;

#[derive(Debug, Clone, Default)]
#[non_exhaustive]
pub(crate) struct TechempowerJson;

impl Example for TechempowerJson {
    type Config = ();

    fn config(&self) -> Self::Config {}

    fn path(&self) -> &'static str {
        "/techempower/json"
    }

    async fn run(
        client: HttpClient,
        _config: Self::Config,
        url: Url,
        _context: ExampleContext,
    ) -> Result<(), ohno::AppError> {
        get_and_drain(client, url, "TechEmpower JSON endpoint returned an error").await
    }
}
