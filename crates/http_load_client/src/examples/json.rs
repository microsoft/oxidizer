// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use fetch::StatusExt;
use http::header::{ACCEPT_LANGUAGE, AUTHORIZATION, CONTENT_TYPE, USER_AGENT};
use http::{HeaderMap, HeaderName, HeaderValue, Method};
use http_load_models::AccessLog;
use layered::Service;
use ohno::bail;

use crate::clients::HttpClient;
use crate::common::ExampleContext;
use crate::examples::Example;
use crate::url::Url;

const CONTENT_TYPE_HEADER: HeaderValue = HeaderValue::from_static("application/json");

const USER_AGENT_HEADER: HeaderValue = HeaderValue::from_static(
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/135.0.0.0 Safari/537.36 Edg/135.0.0.0",
);

// generate 1Kb bearer token

const AUTHORIZATION_HEADER: HeaderValue = HeaderValue::from_static(
    "Bearer XXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXX",
);

const TRACE_PARENT_HEADER: HeaderValue =
    HeaderValue::from_static("00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01");

const TRACE_PARENT: HeaderName = HeaderName::from_static("traceparent");

const ACCEPT_LANGUAGE_HEADER: HeaderValue =
    HeaderValue::from_static("en-US,en;q=0.9,cs;q=0.8,cy;q=0.7");

#[derive(Debug, Clone, Default)]
#[non_exhaustive]
pub(crate) struct Json;

impl Json {
    pub(crate) async fn process(client: HttpClient, url: Url) -> Result<(), ohno::AppError> {
        let model = http_load_models::sample_access_log();

        match client {
            HttpClient::Oxidizer(client) => {
                let mut requester = client.post(url);
                set_common_headers(requester.headers_mut().unwrap());

                let response = requester
                    .json(&model)
                    .fetch_json_ref::<AccessLog>()
                    .await?
                    .ensure_success()?;

                let _count = response.headers().iter().count();
                let mut body = response.into_body();
                let _model: AccessLog = body.read()?;

                Ok(())
            }
            HttpClient::Reqwest(client) => {
                let mut request = client.builder(Method::POST, url).json(&model).build()?;
                set_common_headers(request.headers_mut());

                let response = client.execute(request).await?;

                if !response.status().is_success() {
                    bail!("Request failed with status: {}", response.status());
                }

                let _count = response.headers().iter().count();
                let body = response.bytes().await?;
                let _model: AccessLog = serde_json::from_slice(&body)?;

                Ok(())
            }
        }
    }
}

impl Example for Json {
    type Config = ();

    fn config(&self) -> Self::Config {}

    fn path(&self) -> &'static str {
        "/json"
    }

    async fn run(
        client: HttpClient,
        _config: Self::Config,
        url: Url,
        _context: ExampleContext,
    ) -> Result<(), ohno::AppError> {
        Self::process(client, url).await
    }
}

fn set_common_headers(headers: &mut HeaderMap) {
    headers.insert(CONTENT_TYPE, CONTENT_TYPE_HEADER);
    headers.insert(USER_AGENT, USER_AGENT_HEADER);
    headers.insert(AUTHORIZATION, AUTHORIZATION_HEADER);
    headers.insert(TRACE_PARENT, TRACE_PARENT_HEADER);
    headers.insert(ACCEPT_LANGUAGE, ACCEPT_LANGUAGE_HEADER);
}
