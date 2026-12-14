// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use fetch::StatusExt;
use http::Method;
use layered::Service;

use crate::clients::HttpClient;
use crate::url::Url;

pub(super) async fn get_bytes(
    client: HttpClient,
    url: Url,
    error_hint: &'static str,
) -> Result<bytes::Bytes, ohno::AppError> {
    match client {
        HttpClient::Oxidizer(client) => Ok(client
            .get(url)
            .fetch_bytes()
            .await?
            .ensure_success()?
            .into_body()
            .to_bytes()),
        HttpClient::Reqwest(client) => {
            let request = client.builder(Method::GET, url).build()?;
            let response = client.execute(request).await?;

            if !response.status().is_success() {
                ohno::bail!(
                    "request failed with status {}: {error_hint}",
                    response.status()
                );
            }

            Ok(response.bytes().await?)
        }
    }
}

pub(super) async fn get_and_drain(
    client: HttpClient,
    url: Url,
    error_hint: &'static str,
) -> Result<(), ohno::AppError> {
    match client {
        HttpClient::Oxidizer(client) => {
            client.get(url).fetch_bytes().await?.ensure_success()?;
            Ok(())
        }
        HttpClient::Reqwest(client) => {
            let request = client.builder(Method::GET, url).build()?;
            let response = client.execute(request).await?;

            if !response.status().is_success() {
                ohno::bail!(
                    "request failed with status {}: {error_hint}",
                    response.status()
                );
            }

            _ = response.bytes().await?;
            Ok(())
        }
    }
}
