// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! The JSON transform scenario.
//!
//! Posts an access log, and the server parses it, edits it and serializes the result back rather
//! than answering from a cached body. The payload is similar in size and shape to the `json`
//! scenario, so comparing them shows how parse, mutation and serialization work changes the cost;
//! the exchanges are not byte-for-byte identical.

use ohno::AppError;

use crate::clients::HttpClient;
use crate::common::ExampleContext;
use crate::examples::{Example, Json};
use crate::url::Url;

#[derive(Debug, Clone, Default)]
#[non_exhaustive]
pub(crate) struct JsonTransform;

impl Example for JsonTransform {
    type Config = ();

    fn config(&self) -> Self::Config {}

    fn path(&self) -> &'static str {
        "/json-transform"
    }

    async fn run(
        client: HttpClient,
        _config: Self::Config,
        url: Url,
        _context: ExampleContext,
    ) -> Result<(), AppError> {
        Json::process(client, url).await
    }
}
