// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! The path of a server request, which the field `url.path` records.

use std::fmt::{self, Formatter};
use std::iter;

use data_privacy::{RedactedDisplay, Redactor};
use routerama::RouteHit;
use templated_uri::Uri;

use super::route_fields::RouteParameter;

/// The path of a server request, without the query. If the request matches a route, and the template of the route
/// with the value of each parameter in place of the parameter is the path, each value is redacted according to the
/// data class of its parameter. Otherwise the path is redacted as a whole, as for the template `/static/**`.
pub(crate) struct UrlPath<'a> {
    pub(crate) path: &'a str,
    /// The route that the request matches, and the parameters that have a configured data class.
    pub(crate) route: Option<(&'a [RouteParameter], RouteHit<'a, 'a>)>,
}

impl RedactedDisplay for UrlPath<'_> {
    fn fmt(&self, redactor: &dyn Redactor, f: &mut Formatter<'_>) -> fmt::Result {
        match &self.route {
            Some((parameters, hit)) if path_is_template_with_values(self.path, hit) => {
                template_pieces(hit).try_for_each(|(name, text)| match name {
                    None => f.write_str(text),
                    Some(name) => {
                        let configured = parameters.iter().find(|configured| configured.name == name);
                        redactor.redact(configured.map_or(&Uri::DATA_CLASS, |configured| &configured.data_class), text, f)
                    }
                })
            }
            _ => redactor.redact(&Uri::DATA_CLASS, self.path, f),
        }
    }
}

/// Whether `path` is the template of `hit` with the value of each parameter in place of the parameter.
fn path_is_template_with_values(path: &str, hit: &RouteHit<'_, '_>) -> bool {
    template_pieces(hit).try_fold(path, |rest, (_, text)| rest.strip_prefix(text)) == Some("")
}

/// The pieces of the template of `hit` in order: each text outside the parameters with `None`, and the value of each
/// parameter with the name of the parameter.
fn template_pieces<'h>(hit: &'h RouteHit<'_, '_>) -> impl Iterator<Item = (Option<&'h str>, &'h str)> {
    let mut rest = Some(hit.template().as_str());
    let mut parameter = None;
    iter::from_fn(move || {
        if let Some(parameter) = parameter.take() {
            return Some(parameter);
        }
        let template = rest.take()?;
        // The text of a template outside its parameters cannot hold `{` or `}`, so each `{` starts a parameter, and the
        // next `}` ends it.
        if let Some((text, after_text)) = template.split_once('{')
            && let Some((inside, after_parameter)) = after_text.split_once('}')
        {
            // A parameter with a sub-template, such as `{path=**}`, has its name before `=`.
            let name = inside.split_once('=').map_or(inside, |(name, _)| name);
            // A route that matches has a value for each parameter of its template.
            parameter = Some((Some(name), hit.parameter(name).unwrap_or_default()));
            rest = Some(after_parameter);
            Some((None, text))
        } else {
            Some((None, template))
        }
    })
}
