// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! The full URL of a client request for the field `url.full`.

use std::fmt::{self, Formatter};

use data_privacy::{RedactedDisplay, Redactor};
use templated_uri::Uri;

/// The URI of a client request that has a base URI.
pub(crate) struct FullUrl(Uri);

impl FullUrl {
    /// Returns `None` if `uri` has no base URI, as the URI `/books/1` or the URI `example.com:443` of a `CONNECT` request,
    /// because `url.full` is an absolute URL.
    pub(crate) fn new(uri: Uri) -> Option<Self> {
        let (base_uri, path_and_query) = uri.into_parts();
        Some(Self(Uri::from_parts(base_uri?, path_and_query)))
    }
}

impl RedactedDisplay for FullUrl {
    fn fmt(&self, redactor: &dyn Redactor, f: &mut Formatter<'_>) -> fmt::Result {
        RedactedDisplay::fmt(&self.0, redactor, f)
    }
}
