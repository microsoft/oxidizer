// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! The path of a server request, which the field `url.path` records.

use std::fmt::{self, Formatter};
use std::ops::Range;

use data_privacy::{RedactedDisplay, Redactor};
use routerama::RouteHit;
use templated_uri::Uri;

use super::route_fields::RouteParameter;

/// The path of a server request, without the query. If the request matches a route, the value of each parameter is
/// redacted according to the data class of its parameter. The text between the values is written as is if it is the
/// text of the template, else redacted according to [`Uri::DATA_CLASS`], as for what the wildcard of `/static/**`
/// matched. If the request matches no route, the whole path is redacted according to `Uri::DATA_CLASS`.
pub(crate) struct UrlPath<'a> {
    pub(crate) path: &'a str,
    /// The route that the request matches, and the parameters that have a configured data class.
    pub(crate) route: Option<(&'a [RouteParameter], RouteHit<'a, 'a>)>,
}

impl RedactedDisplay for UrlPath<'_> {
    fn fmt(&self, redactor: &dyn Redactor, f: &mut Formatter<'_>) -> fmt::Result {
        let Some((configured_parameters, route_hit)) = &self.route else {
            return redactor.redact(&Uri::DATA_CLASS, self.path, f);
        };
        let mut remaining_template = route_hit.template().as_str();
        let mut remaining_path = self.path;
        // The literal text of a template cannot hold `{` or `}`, so each `{` starts a parameter, and the next
        // `}` ends it.
        while let Some((literal, after_literal)) = remaining_template.split_once('{')
            && let Some((parameter, after_parameter)) = after_literal.split_once('}')
        {
            remaining_template = after_parameter;
            // A parameter with a sub-template, such as `{path=**}`, has its name before `=`.
            let name = parameter.split_once('=').map_or(parameter, |(name, _)| name);
            // The walk skips a value outside the path, such as the empty value of a `**` that matched nothing.
            if let Some(value) = route_hit.parameter(name)
                && let Some(value_range) = substr_range(remaining_path, value)
            {
                write_text(&remaining_path[..value_range.start], literal, redactor, f)?;
                let configured_class = configured_parameters
                    .iter()
                    .find(|configured| configured.name == name)
                    .map(|configured| &configured.data_class);
                redactor.redact(configured_class.unwrap_or(&Uri::DATA_CLASS), value, f)?;
                remaining_path = &remaining_path[value_range.end..];
            }
        }
        write_text(remaining_path, remaining_template, redactor, f)
    }
}

/// Writes `path_text` as is if it is the `literal` text of the template, else redacts it according to
/// [`Uri::DATA_CLASS`].
fn write_text(path_text: &str, literal: &str, redactor: &dyn Redactor, f: &mut Formatter<'_>) -> fmt::Result {
    if path_text == literal {
        f.write_str(path_text)
    } else {
        redactor.redact(&Uri::DATA_CLASS, path_text, f)
    }
}

/// The range of `value` in `path`, if `value` is a part of `path`, as [`RouteHit::parameter`] returns each value.
fn substr_range(path: &str, value: &str) -> Option<Range<usize>> {
    // `str::substr_range` does the same, but it is unstable.
    let start = value.as_ptr().addr().wrapping_sub(path.as_ptr().addr());
    let end = start.wrapping_add(value.len());
    (path.get(start..end) == Some(value)).then_some(start..end)
}
