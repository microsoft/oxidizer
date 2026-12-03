// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! The full URL of a client request, which the field `url.full` records.

use std::fmt::{self, Formatter, Write};

use data_privacy::{RedactedDisplay, Redactor};
use templated_uri::{BaseUri, PathAndQuery, Uri};

use crate::shared::known_scheme;

/// The URI of a client request: its base URI, and its path and query.
pub(crate) struct FullUrl {
    base_uri: Option<BaseUri>,
    path_and_query: Option<PathAndQuery>,
}

impl FullUrl {
    /// Returns `None` if `uri` has neither a base URI nor a path, as the URI `example.com:443` of a `CONNECT` request.
    pub(crate) fn new(uri: Uri) -> Option<Self> {
        match uri.into_parts() {
            (None, None) => None,
            (base_uri, path_and_query) => Some(Self { base_uri, path_and_query }),
        }
    }
}

impl RedactedDisplay for FullUrl {
    /// Writes the base URI as [`BaseUri`] displays it, but without a user name and a password. Then writes the path and
    /// the query, redacted according to their data classes, and joined to the base path as [`Uri`] joins them.
    fn fmt(&self, redactor: &dyn Redactor, f: &mut Formatter<'_>) -> fmt::Result {
        let path_and_query = fmt::from_fn(|f| match &self.path_and_query {
            Some(path_and_query) => RedactedDisplay::fmt(path_and_query, redactor, f),
            None => Ok(()),
        });
        let Some(base_uri) = &self.base_uri else {
            return write!(f, "{path_and_query}");
        };
        write!(f, "{}://{}", base_uri.scheme(), base_uri.host())?;
        let default_port = known_scheme(base_uri.scheme().as_str()).map(|(_, port)| port);
        if let Some(port) = base_uri.port().filter(|port| Some(*port) != default_port) {
            write!(f, ":{port}")?;
        }
        f.write_str(base_uri.path().as_str())?;
        write!(
            WithoutLeadingSlashes {
                formatter: f,
                at_start: true,
            },
            "{path_and_query}"
        )
    }
}

/// Writes text to a formatter without the slashes at the start of the text. The base path ends with a slash, so
/// [`Uri`] joins the path to it without the leading slashes of the path.
struct WithoutLeadingSlashes<'a, 'f> {
    formatter: &'a mut Formatter<'f>,
    at_start: bool,
}

impl Write for WithoutLeadingSlashes<'_, '_> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let s = if self.at_start { s.trim_start_matches('/') } else { s };
        self.at_start &= s.is_empty();
        self.formatter.write_str(s)
    }
}
