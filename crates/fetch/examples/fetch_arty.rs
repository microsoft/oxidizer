// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Sends an HTTP `GET` request on the Arty runtime.
//!
//! This example uses [`HttpClient::new_arty`](fetch::HttpClient::new_arty) with `&Context` as a
//! convenience path for demos. It creates an instance-local memory pool and uses no-op telemetry.
//! Production services should supply application-owned memory and telemetry through
//! [`ArtyDeps::from_context`](fetch::arty::ArtyDeps::from_context) and
//! [`HttpClient::builder_arty`](fetch::HttpClient::builder_arty).
//!
//! This example declares `required-features = ["arty", "rustls"]` in
//! `crates/fetch/Cargo.toml`, so these intra-doc links are available whenever Cargo compiles or
//! documents the example.

use arty::task::Context;
use fetch::HttpClient;
use ohno::AppError;

#[arty::main]
async fn main(cx: Context) -> Result<(), AppError> {
    let client = HttpClient::new_arty(&cx);
    let response = client.get("https://example.com").fetch().await?;
    println!("Request completed with status: {}", response.status());
    Ok(())
}
