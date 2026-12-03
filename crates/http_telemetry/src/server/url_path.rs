// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! The path of a server request, which the field `url.path` records.

use std::fmt::{self, Formatter};

use data_privacy::{RedactedDisplay, Redactor};
use routerama::RouteHit;
use templated_uri::Uri;

use super::route_fields::RouteParameter;

/// The path of a server request, without the query.
pub(crate) enum UrlPath<'a> {
    /// The path of a request that matches a route. It is the template of the route, with the value of each parameter
    /// in place of the parameter, redacted according to the data class of the parameter.
    Route(&'a [RouteParameter], RouteHit<'a, 'a>),
    /// The path of a request that matches no route. It is redacted as a whole.
    Unmatched(&'a str),
}

impl RedactedDisplay for UrlPath<'_> {
    fn fmt(&self, redactor: &dyn Redactor, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Route(parameters, hit) => {
                let mut rest = hit.template().as_str();
                // The text of a template outside its parameters cannot hold `{` or `}`, so each `{` starts a
                // parameter, and the next `}` ends it.
                while let Some((text, after_text)) = rest.split_once('{')
                    && let Some((parameter, after_parameter)) = after_text.split_once('}')
                {
                    f.write_str(text)?;
                    // A parameter with a sub-template, such as `{path=**}`, has its name before `=`.
                    let name = parameter.split_once('=').map_or(parameter, |(name, _)| name);
                    let configured = parameters.iter().find(|configured| configured.name == name);
                    // A route that matches has a value for each parameter of its template.
                    let value = hit.parameter(name).unwrap_or_default();
                    redactor.redact(configured.map_or(&Uri::DATA_CLASS, |configured| &configured.data_class), value, f)?;
                    rest = after_parameter;
                }
                f.write_str(rest)
            }
            Self::Unmatched(path) => redactor.redact(&Uri::DATA_CLASS, path, f),
        }
    }
}
