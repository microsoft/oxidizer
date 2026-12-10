// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![expect(
    clippy::missing_panics_doc,
    reason = "non prodution code only used for load tests"
)]

use performables::arc::Arc;
use std::str::FromStr;

use http::Uri;
use http::uri::PathAndQuery;

#[derive(Debug, Clone)]
pub struct Url(Arc<Inner>);

impl Url {
    #[must_use]
    pub fn host(&self) -> &str {
        self.0
            .uri
            .host()
            .expect("load test URL must include a host")
    }

    #[must_use]
    pub fn port(&self) -> u16 {
        self.0.uri.port_u16().unwrap_or(80)
    }

    /// Reports whether the URL uses HTTPS.
    #[must_use]
    pub(crate) fn is_https(&self) -> bool {
        self.0
            .uri
            .scheme_str()
            .is_some_and(|scheme| scheme.eq_ignore_ascii_case("https"))
    }

    #[must_use]
    pub fn with_path(&self, path: &'static str) -> Self {
        let mut parts = self.0.uri.clone().into_parts();
        parts.path_and_query = Some(PathAndQuery::from_static(path));
        let uri = Uri::from_parts(parts)
            .expect("replacing only the path and query must preserve URI validity");

        Self(Arc::new(Inner {
            reqwest_url: reqwest::Url::parse(&uri.to_string())
                .expect("HTTP URI with a static path must remain a valid URL"),
            uri,
        }))
    }

    #[must_use]
    pub fn into_reqwest_url(self) -> reqwest::Url {
        self.0.reqwest_url.clone()
    }
}

impl From<&str> for Url {
    fn from(value: &str) -> Self {
        Self(Arc::new(Inner {
            reqwest_url: reqwest::Url::parse(value).expect("invalid URL"),
            uri: Uri::from_str(value).expect("invalid URI"),
        }))
    }
}

impl From<Url> for Uri {
    fn from(value: Url) -> Self {
        value.0.uri.clone()
    }
}

impl TryFrom<Url> for templated_uri::Uri {
    type Error = templated_uri::UriError;

    fn try_from(value: Url) -> Result<Self, Self::Error> {
        Self::try_from(value.0.uri.clone())
    }
}

#[derive(Debug)]
struct Inner {
    reqwest_url: reqwest::Url,
    uri: Uri,
}
