// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! # HTTP client telemetry
//!
//! This example:
//!
//! 1. Creates an `observed` sink that prints each event to the console.
//! 2. Passes that sink to an HTTP client through its deps.
//! 3. Sends requests that emit events.
//! 4. Classifies URI components for telemetry.
//! 5. Uses a fake handler without network I/O.

use data_privacy::{DataClass, Sensitive};
use fetch::HttpClient;
use fetch::fake::FakeDeps;
use http::StatusCode;
use observed::Enrichment;
use observed::enrichment::EnrichFutureExt;
use templated_uri::{BaseUri, EscapedString, Uri, templated};

const UNKNOWN: DataClass = DataClass::new("unknown", "unknown");

#[path = "util/utils.rs"]
mod utils;

#[templated(template = "/path/to{/public,secret}")]
#[derive(Clone)]
struct ResourcePath {
    #[unredacted]
    public: EscapedString,
    secret: Sensitive<EscapedString>,
}

/// A custom dimension for the events of each request in its scope.
#[derive(Enrichment)]
struct Extra {
    #[dimension(log = "extra", metric = "extra")]
    #[unredacted]
    extra: &'static str,
}

#[tokio::main]
async fn main() -> Result<(), ohno::AppError> {
    // Create an `observed` sink that prints each event to stdout.
    let sink = utils::print_sink();

    // The fake handler returns responses without network I/O.
    let client = HttpClient::builder_fake(StatusCode::OK, FakeDeps::with_clock(&tick::Clock::new_frozen(), sink.clone())).build();

    // Send 10 requests with a string URI.
    for _ in 0..10 {
        _ = async { client.get("https://example.com/path/to/resource").fetch().await }
            // Add a custom dimension to the events of this request.
            .enrich(&sink, Extra { extra: "extra_value" })
            .await?
            .into_body();
    }

    let resource_path = ResourcePath {
        public: EscapedString::from_static("public_resource"),
        secret: Sensitive::new(EscapedString::from_static("secret_resource"), UNKNOWN),
    };

    let target = Uri::default()
        .with_base(BaseUri::from_static("https://example.com"))
        .with_path_and_query(resource_path);

    // Send 10 requests with a templated URI.
    for _ in 0..10 {
        _ = client.get(target.clone()).fetch().await?.into_body();
    }

    println!("All requests are complete.");

    Ok(())
}
