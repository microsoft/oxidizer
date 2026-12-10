// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! WinHTTP-backed Fetch client configuration.

use arty::task::Context as ArtyContext;
use bytesbuf::mem::GlobalPool;
use bytesbuf::mem::OpaqueMemory;
use fetch::HttpClient as FetchHttpClient;
use fetch_winhttp::{HttpClientWinHttpExt as _, WinHttpDeps, WinHttpTlsConfig};

use crate::clients::HttpClient;
use crate::clients::oxidizer::configure_fetch_transport;
use crate::common::{RequestPipeline, ResponseCompression};
use crate::runners::RunOptions;

pub(super) fn create_client(builtins: &ArtyContext, options: &RunOptions) -> HttpClient {
    debug_assert_eq!(
        options.compression,
        ResponseCompression::None,
        "WinHTTP compression must remain transport-controlled"
    );

    // Load targets commonly use self-signed certificates, matching the insecure
    // validation policy used by the other load-test transports.
    let tls = WinHttpTlsConfig::builder()
        .accept_invalid_certs(true)
        .accept_invalid_hostnames(true)
        .build();
    let deps = WinHttpDeps::builder(
        builtins.clock().clone(),
        OpaqueMemory::new(GlobalPool::new()),
        observed::Sink::noop(),
    )
    .tls(tls)
    .build();
    let builder = configure_fetch_transport(FetchHttpClient::builder_winhttp(deps), options);
    let builder = match options.request_pipeline {
        RequestPipeline::Minimal => builder.minimal_pipeline(),
        RequestPipeline::Standard => builder,
    };

    HttpClient::Oxidizer(builder.build())
}
