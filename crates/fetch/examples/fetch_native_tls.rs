// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Enables native TLS for the HTTP client.

use arty::task::Context;
use bytesbuf::mem::GlobalPool;
use fetch::HttpClient;
use fetch::arty::ArtyDeps;
use fetch::tls::TlsOptions;
use observed::Sink;

#[arty::main]
async fn main(cx: Context) -> Result<(), ohno::AppError> {
    // An application passes its own sink. `Sink::noop()` drops every event.
    let client = HttpClient::builder_arty(ArtyDeps::from_context(&cx, GlobalPool::new(), Sink::noop()))
        .tls_options(TlsOptions::new_native_tls())
        .build();

    let response = client.get("https://example.com").fetch().await?;

    println!("Request completed with status: {}", response.status());

    Ok(())
}
