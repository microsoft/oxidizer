// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Sends a GET request on Arty.

use arty::task::Context;
use fetch::HttpClient;

#[arty::main]
async fn main(cx: Context) -> Result<(), ohno::AppError> {
    let client = HttpClient::new_arty(&cx);
    let response = client.get("https://example.com").fetch().await?;
    println!("Request completed with status: {}", response.status());
    Ok(())
}
