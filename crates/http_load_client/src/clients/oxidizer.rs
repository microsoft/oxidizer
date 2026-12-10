// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Oxidizer/Fetch HTTP client configuration.

use fetch::HttpClientBuilder;
use fetch::options::DecompressionFormat;

use crate::common::{RequestPipeline, ResponseCompression};
use crate::runners::RunOptions;

/// Configures the fetch HTTP client builder with the specified options.
pub(super) fn configure_fetch_client(
    builder: HttpClientBuilder,
    options: &RunOptions,
) -> HttpClientBuilder {
    let builder = configure_fetch_transport(builder, options);

    let builder = match options.request_pipeline {
        RequestPipeline::Minimal => builder.minimal_pipeline(),
        RequestPipeline::Standard => builder,
    };

    configure_compression(builder, options.compression)
}

/// Applies settings shared by Fetch transports before selecting a request pipeline.
pub(super) fn configure_fetch_transport(
    builder: HttpClientBuilder,
    options: &RunOptions,
) -> HttpClientBuilder {
    builder
        .supported_http_versions(options.protocol.into())
        .insecure_allow_http()
}

fn configure_compression(
    builder: HttpClientBuilder,
    compression: ResponseCompression,
) -> HttpClientBuilder {
    match compression {
        ResponseCompression::None => builder,
        ResponseCompression::Gzip => builder.decompression(&[DecompressionFormat::Gzip]),
        ResponseCompression::Deflate => builder.decompression(&[DecompressionFormat::Deflate]),
        ResponseCompression::Brotli => builder.decompression(&[DecompressionFormat::Brotli]),
    }
}
