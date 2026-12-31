// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Sends an HTTP `GET` request on Tokio.
//!
//! This is the only example that uses the bundled Tokio transport. The other examples use Arty.
//!
//! [`HttpClient::new_tokio`](fetch::HttpClient::new_tokio) is a convenience path for demos. It
//! creates an instance-local memory pool and uses no-op telemetry. Production services should
//! supply application-owned memory and telemetry through
//! [`TokioDeps::new`](fetch::tokio::TokioDeps::new) and
//! [`HttpClient::builder_tokio`](fetch::HttpClient::builder_tokio).

use fetch::HttpClient;

#[tokio::main]
async fn main() -> Result<(), ohno::AppError> {
    let client = HttpClient::new_tokio();

    let response = client.get("https://example.com").fetch().await?;
    println!("Request completed with status: {}", response.status());

    Ok(())
}
