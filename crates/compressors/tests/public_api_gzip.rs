// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Public gzip format contracts.

use compressors::format::Format;

#[test]
fn content_encoding_parsing_is_case_insensitive_and_trims() {
    assert_eq!(Format::from_content_encoding("GZIP"), Some(Format::Gzip));
    assert_eq!(Format::from_content_encoding("  gzip  "), Some(Format::Gzip));
    assert_eq!(Format::from_content_encoding("x-gzip"), Some(Format::Gzip));
    assert_eq!(Format::from_content_encoding("identity"), None);
    assert_eq!(Format::from_content_encoding(""), None);
}
