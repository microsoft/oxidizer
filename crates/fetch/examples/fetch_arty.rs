// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Sends a GET request on Arty.
//!
//! This demo uses convenience dependencies with instance-local memory and no-op telemetry.
//! Production services can forward their resources through
//! [`ArtyDeps::from_context`](fetch::arty::ArtyDeps::from_context).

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
