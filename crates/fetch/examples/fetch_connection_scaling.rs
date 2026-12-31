// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Sends concurrent requests to example.com. The pool can add connections based on the negotiated
//! HTTP version and the server limits.

use std::time::Duration;

use arty::task::Context;
use bytesbuf::mem::GlobalPool;
use fetch::HttpClient;
use fetch::arty::ArtyDeps;
use fetch::options::ConnectionPoolOptions;
use tracing::info;

#[path = "util/utils.rs"]
mod utils;

const CONCURRENT_REQUESTS: usize = 20;
const URL: &str = "https://example.com";

#[arty::main]
async fn main(cx: Context) -> Result<(), ohno::AppError> {
    utils::init_tracing();

    // The sink prints the request events and the connection events.
    let deps = ArtyDeps::from_context(&cx, GlobalPool::new(), utils::print_sink());
    let clock = deps.clock.clone();

    let client = HttpClient::builder_arty(deps)
        .connection_pool_options(ConnectionPoolOptions::default().connection_idle_timeout(Duration::from_secs(5)))
        .build();

    let mut handles = vec![];

    // This request burst can create more connections, depending on protocol and server limits.
    for _ in 0..CONCURRENT_REQUESTS {
        let client_clone = client.clone();
        let handle = cx
            .scheduler()
            .spawn(move |_| async move { client_clone.get(URL).fetch_text().await });

        handles.push(handle);
    }

    // Wait for every request.
    for handle in handles {
        handle.await??;
    }

    info!(
        "Sent {} concurrent requests. The application stops after 10 seconds. \
    Inspect the logs for idle connection closures.",
        CONCURRENT_REQUESTS
    );

    clock.delay(Duration::from_secs(10)).await;

    Ok(())
}
