// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use crate::clients::HttpClient;
use crate::common::ExampleContext;
use crate::examples::Example;
use crate::examples::support::get_and_drain;
use crate::url::Url;

#[derive(Debug, Clone, Default)]
#[non_exhaustive]
pub(crate) struct HelloWorld;

impl Example for HelloWorld {
    type Config = ();

    fn config(&self) -> Self::Config {}

    fn path(&self) -> &'static str {
        "/hello-world"
    }

    async fn run(
        client: HttpClient,
        _config: Self::Config,
        url: Url,
        _context: ExampleContext,
    ) -> Result<(), ohno::AppError> {
        get_and_drain(client, url, "hello-world endpoint returned an error").await
    }
}
