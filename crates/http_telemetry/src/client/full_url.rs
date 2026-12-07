// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! The full URL of a client request for the field `url.full`.

use std::cell::Cell;
use std::fmt::{self, Formatter, Write};

use data_privacy::{DataClass, RedactedDisplay, Redactor};
use templated_uri::{BaseUri, PathAndQuery, Uri};

use crate::shared::known_scheme;

/// The URI of a client request: its base URI, and its path and query.
pub(crate) struct FullUrl {
    base_uri: BaseUri,
    path_and_query: Option<PathAndQuery>,
}

impl FullUrl {
    /// Returns `None` if `uri` has no base URI, as the URI `/books/1` or the URI `example.com:443` of a `CONNECT` request,
    /// because `url.full` is an absolute URL.
    pub(crate) fn new(uri: Uri) -> Option<Self> {
        match uri.into_parts() {
            (Some(base_uri), path_and_query) => Some(Self { base_uri, path_and_query }),
            (None, _) => None,
        }
    }
}

impl RedactedDisplay for FullUrl {
    /// Writes the scheme, the host, the port and the path of the base URI. Then writes the path and the query, redacted
    /// according to their data classes, without the slashes that the request drops when it joins them to the base path.
    fn fmt(&self, redactor: &dyn Redactor, f: &mut Formatter<'_>) -> fmt::Result {
        let in_leading_slashes = Cell::new(true);
        let path_redactor = PathRedactor {
            redactor,
            in_leading_slashes: &in_leading_slashes,
        };
        let path_and_query = fmt::from_fn(|f| match &self.path_and_query {
            Some(path_and_query) => RedactedDisplay::fmt(path_and_query, &path_redactor, f),
            None => Ok(()),
        });
        let base_uri = &self.base_uri;
        write!(f, "{}://{}", base_uri.scheme(), base_uri.host())?;
        let default_port = known_scheme(base_uri.scheme().as_str()).map(|(_, port)| port);
        if let Some(port) = base_uri.port().filter(|port| Some(*port) != default_port) {
            write!(f, ":{port}")?;
        }
        f.write_str(base_uri.path().as_str())?;
        write!(
            LeadingSlashTrimmer {
                formatter: f,
                in_leading_slashes: &in_leading_slashes,
            },
            "{path_and_query}"
        )
    }
}

/// Writes text to a formatter without the slashes at the start of the path. The base path ends with a slash, so the
/// request joins the path to it without these slashes.
struct LeadingSlashTrimmer<'a, 'f> {
    formatter: &'a mut Formatter<'f>,
    in_leading_slashes: &'a Cell<bool>,
}

impl Write for LeadingSlashTrimmer<'_, '_> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let s = if self.in_leading_slashes.get() {
            s.trim_start_matches('/')
        } else {
            s
        };
        if !s.is_empty() {
            self.in_leading_slashes.set(false);
        }
        self.formatter.write_str(s)
    }
}

/// Redacts each value of the path and the query with `redactor`. Then sets `in_leading_slashes` to `false` if the value
/// has a character other than a slash, because [`LeadingSlashTrimmer`] does not see a value that `redactor` erases.
struct PathRedactor<'a> {
    redactor: &'a dyn Redactor,
    in_leading_slashes: &'a Cell<bool>,
}

impl Redactor for PathRedactor<'_> {
    fn redacts(&self, data_class: &DataClass) -> bool {
        self.redactor.redacts(data_class)
    }

    fn redact(&self, data_class: &DataClass, value: &str, output: &mut dyn Write) -> fmt::Result {
        let result = self.redactor.redact(data_class, value, output);
        if value.contains(|character| character != '/') {
            self.in_leading_slashes.set(false);
        }
        result
    }
}
