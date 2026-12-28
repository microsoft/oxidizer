// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Uses [`fundle`] to build an HTTP client with an `observed` sink that prints each event and a custom
//! rustls certificate verifier.

use std::sync::Arc;

use arty::task::Context;
use bytesbuf::mem::{GlobalPool, OpaqueMemory};
use fetch::HttpClient;
use fetch::arty::ArtyDeps;
use fetch::tls::TlsOptions;
use observed::Sink;
use ohno::ErrorExt;
use rustls::client::danger::ServerCertVerifier;
use rustls::crypto::CryptoProvider;

#[path = "util/utils.rs"]
mod utils;

#[fundle::bundle]
struct App {
    memory: OpaqueMemory,
    sink: Sink,
    client: HttpClient,
}

/// Builds a custom rustls server certificate verifier.
///
/// This implementation delegates to the platform trust store through
/// [`rustls_platform_verifier::Verifier`]. The hook accepts another [`ServerCertVerifier`].
fn custom_verifier(provider: Arc<CryptoProvider>) -> Arc<dyn ServerCertVerifier> {
    Arc::new(
        rustls_platform_verifier::Verifier::new(provider)
            .expect("the platform certificate verifier must initialize with the supplied crypto provider"),
    )
}

#[arty::main]
async fn main(cx: Context) -> Result<(), ohno::AppError> {
    // Use fundle to construct App.
    let app = App::builder()
        .memory(|_| OpaqueMemory::new(GlobalPool::new()))
        // The sink prints the request events and the connection events.
        .sink(|_| utils::print_sink())
        .client(|x| {
            // The Arty task context supplies the clock, the scheduler, and the I/O service.
            let deps = ArtyDeps::from_context(&cx, x.memory().clone(), x.sink().clone());
            HttpClient::builder_arty(deps)
                .tls_options(TlsOptions::builder_rustls().server_certificate_verifier(custom_verifier).build())
                .build()
        })
        .build();

    // Send a request.
    match app.client.get("https://www.example.com").fetch().await {
        Ok(response) => {
            println!("Request succeeded, status: {}", response.status());
        }
        Err(e) => {
            println!("Request failed, message: {}", e.message());
        }
    }

    Ok(())
}
