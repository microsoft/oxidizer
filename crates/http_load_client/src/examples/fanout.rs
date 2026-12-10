// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use fetch::Uri;
use futures::future::try_join_all;
use ohno::AppError;
use templated_uri::EscapedString;

use crate::clients::HttpClient;
use crate::common::ExampleContext;
use crate::examples::Example;
use crate::examples::Json;
use crate::url::Url;

const FANOUT_COUNT: usize = 2000;

/// Fan-out example demonstrates the performance for a scenario where the consumer
/// fans one request out to many downstream requests.
///
/// This scenario checks memory use and latency when one request produces many downstream
/// requests.
#[derive(Debug, Clone, Default)]
#[non_exhaustive]
pub(crate) struct Fanout;

impl Example for Fanout {
    type Config = ();

    fn config(&self) -> Self::Config {}

    fn path(&self) -> &'static str {
        "/json"
    }

    async fn run(
        client: HttpClient,
        _config: Self::Config,
        url: Url,
        context: ExampleContext,
    ) -> Result<(), AppError> {
        let mut results = Vec::with_capacity(FANOUT_COUNT);
        let scheduler = &context.scheduler;

        for id in 0..FANOUT_COUNT {
            let client_clone = client.clone();
            let url_clone = url.clone();

            let future = async move {
                // simulate URI template expansion and conversion to a full URI
                let endpoint = FanoutEndpoint {
                    tenant_id: EscapedString::from(format!("tenant-{id}")),
                    domain: EscapedString::from(format!("domain-{id}")),
                };

                let uri = Uri::from(endpoint);
                let _uri = http::Uri::try_from(uri)?;

                Json::process(client_clone, url_clone).await
            };

            // Saves around 70MB due to vector not needing to store large futures
            let future = Box::pin(future);

            results.push(async move { scheduler.spawn(future).await? });
        }

        try_join_all(results).await?;

        Ok(())
    }
}

// The template exercises escaped path and query values in every fan-out request.
#[templated_uri::templated(
    template = "/dsapi/v0.1/{tenant_id}/Users/Exchange.FindByPrefixedIdentity(prefixedIdentity='OID:{domain}@{tenant_id}')?$select=ObjectId,mailboxLocations",
    unredacted
)]
struct FanoutEndpoint {
    tenant_id: EscapedString,
    domain: EscapedString,
}
