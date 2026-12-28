// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Public content-encoding contracts for the deflate and zlib combination.

use compressors::format::Format;

#[test]
fn http_deflate_token_means_zlib() {
    assert_eq!(Format::from_content_encoding("deflate"), Some(Format::Zlib));
    assert_eq!(Format::Deflate.content_encoding(), None);
}
