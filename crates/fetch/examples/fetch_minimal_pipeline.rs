// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Creates an HTTP client with the minimal pipeline.
//!
//! The minimal pipeline contains no middleware.

use arty::task::Context;
use bytesbuf::mem::GlobalPool;
use fetch::HttpClient;
use fetch::arty::ArtyDeps;

#[path = "util/utils.rs"]
mod utils;

#[arty::main]
async fn main(cx: Context) -> Result<(), ohno::AppError> {
    // This client uses no middleware.
    // The sink prints the connection events.
    let client = HttpClient::builder_arty(ArtyDeps::from_context(&cx, GlobalPool::new(), utils::print_sink()))
        .minimal_pipeline()
        .build();

    let response = client.get("https://example.com").fetch().await?;

    println!("response, status code: {}", response.status());

    Ok(())
}
