// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Creates an HTTP client with the minimal pipeline.
//!
//! The minimal pipeline contains no middleware.

use fetch::HttpClient;

#[path = "util/utils.rs"]
mod utils;

#[tokio::main]
async fn main() -> Result<(), ohno::AppError> {
    // This client uses no middleware.
    // The sink prints the connection events.
    let client = HttpClient::builder_tokio(fetch::tokio::TokioDeps::new(
        &tick::Clock::new_tokio(),
        bytesbuf::mem::GlobalPool::new(),
        utils::print_sink(),
    ))
    .minimal_pipeline()
    .build();

    let response = client.get("https://example.com").fetch().await?;

    println!("response, status code: {}", response.status());

    Ok(())
}
