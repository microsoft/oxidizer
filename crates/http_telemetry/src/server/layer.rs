// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! The server layer: its configuration and the methods that set it.

use std::any::type_name;
use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use data_privacy::{DataClass, IntoDataClass};
use http::{HeaderMap, HeaderName};
use layered::Layer;
use observed::Sink;
use routerama::RouteTable;
use templated_uri::BasePath;

use super::excluded_paths::ExcludedPaths;
use super::route_fields::RouteFields;
use crate::body_buffer::{DEFAULT_BODY_SIZE_LIMIT, MAX_BODY_SIZE_LIMIT};
use crate::config::{ServerConfig, body_options};
use crate::header_fields::{HeaderField, REQUEST_HEADER_PREFIX, RESPONSE_HEADER_PREFIX, header_fields};
use crate::media_types::{MediaTypeError, MediaTypes};
use crate::telemetry::Role;
use crate::{Telemetry, TelemetryLayer};

/// Server-side configuration held by a [`TelemetryLayer`].
///
/// A server accepts requests and responds to them. Create its layer with [`Telemetry::server`].
#[derive(Clone)]
#[non_exhaustive]
pub struct Server {
    pub(crate) excluded_paths: ExcludedPaths,
    pub(crate) route_resolver: Option<Arc<dyn RouteTable + Send + Sync>>,
    pub(crate) route_parameter_data_classes: BTreeMap<String, DataClass>,
    pub(crate) route_fields: Option<Arc<RouteFields>>,
    pub(crate) request_header_data_classes: HeaderMap<DataClass>,
    pub(crate) request_header_fields: Option<Arc<[HeaderField]>>,
    pub(crate) response_header_data_classes: HeaderMap<DataClass>,
    pub(crate) response_header_fields: Option<Arc<[HeaderField]>>,
    pub(crate) request_body_media_types: MediaTypes,
    pub(crate) request_body_data_class: Option<DataClass>,
    pub(crate) response_body_media_types: MediaTypes,
    pub(crate) response_body_data_class: Option<DataClass>,
    pub(crate) body_size_limit: usize,
    pub(crate) log_exception_messages: bool,
}

impl fmt::Debug for Server {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct(type_name::<Self>()).finish_non_exhaustive()
    }
}

impl Server {
    fn new(config: &ServerConfig, route_resolver: Option<Arc<dyn RouteTable + Send + Sync>>, body_size_limit: usize) -> Self {
        let request_header_data_classes: HeaderMap<DataClass> = config.request_header_data_classes.clone().into_iter().collect();
        let request_header_fields = header_fields(&request_header_data_classes, REQUEST_HEADER_PREFIX);
        let response_header_data_classes: HeaderMap<DataClass> = config.response_header_data_classes.clone().into_iter().collect();
        let response_header_fields = header_fields(&response_header_data_classes, RESPONSE_HEADER_PREFIX);
        let (request_body_media_types, request_body_data_class) = body_options(config.log_request_bodies.as_ref());
        let (response_body_media_types, response_body_data_class) = body_options(config.log_response_bodies.as_ref());
        let mut server = Self {
            excluded_paths: ExcludedPaths::new(config.excluded_paths.iter().cloned()),
            route_resolver,
            route_parameter_data_classes: config.route_parameter_data_classes.clone(),
            route_fields: None,
            request_header_data_classes,
            request_header_fields,
            response_header_data_classes,
            response_header_fields,
            request_body_media_types,
            request_body_data_class,
            response_body_media_types,
            response_body_data_class,
            body_size_limit,
            log_exception_messages: config.log_exception_messages,
        };
        server.route_fields = RouteFields::new(&server).map(Arc::new);
        server
    }
}

impl Telemetry<()> {
    /// Creates a [`Layer::layer`](layered::Layer::layer) whose middleware produces telemetry about incoming HTTP
    /// requests.
    #[must_use]
    pub fn server(sink: Sink) -> TelemetryLayer<Server> {
        TelemetryLayer::new(sink, Server::new(&ServerConfig::default(), None, DEFAULT_BODY_SIZE_LIMIT))
    }
}

/// Server-only configuration.
impl TelemetryLayer<Server> {
    /// Sets request base paths to be excluded from telemetry.
    ///
    /// # Examples
    ///
    /// ```
    /// use http_telemetry::Telemetry;
    /// use observed::Sink;
    /// use templated_uri::BasePath;
    ///
    /// # fn build(sink: Sink) {
    /// let layer = Telemetry::server(sink).excluded_paths([BasePath::from_static("/health/")]);
    /// # let _ = layer;
    /// # }
    /// ```
    #[must_use]
    pub fn excluded_paths(mut self, paths: impl IntoIterator<Item = impl Into<BasePath>>) -> Self {
        self.role.excluded_paths = ExcludedPaths::new(paths);
        self
    }

    /// Sets the resolver that matches each request to its route.
    ///
    /// The middleware does not see how the application routes a request, so it matches the request again with this
    /// resolver. If a route matches, the events of the request have the field `http.route`.
    #[must_use]
    pub fn route_resolver(mut self, resolver: impl RouteTable + Send + Sync + 'static) -> Self {
        self.role.route_resolver = Some(Arc::new(resolver));
        self.role.route_fields = RouteFields::new(&self.role).map(Arc::new);
        self
    }

    /// Adds route parameters to log and their data classes for redaction.
    ///
    /// By default, no route parameter is logged in a field of its own, and the value of each route parameter in
    /// `url.path` is redacted according to [`Uri::DATA_CLASS`](templated_uri::Uri::DATA_CLASS). If the layer has a
    /// [resolver](Self::route_resolver), each parameter added here is logged in a field of its own. Its value in this
    /// field and in `url.path` is redacted according to its data class.
    #[must_use]
    pub fn route_parameter_data_classes(mut self, data_classes: impl IntoIterator<Item = (impl Into<String>, impl IntoDataClass)>) -> Self {
        for (name, class) in data_classes {
            self.role.route_parameter_data_classes.insert(name.into(), class.into_data_class());
        }
        self.role.route_fields = RouteFields::new(&self.role).map(Arc::new);
        self
    }

    /// Adds request headers to log and their data classes for redaction.
    ///
    /// By default, no request header is logged.
    #[must_use]
    pub fn request_header_data_classes(mut self, data_classes: impl IntoIterator<Item = (HeaderName, impl IntoDataClass)>) -> Self {
        for (name, class) in data_classes {
            self.role.request_header_data_classes.insert(name, class.into_data_class());
        }
        self.role.request_header_fields = header_fields(&self.role.request_header_data_classes, REQUEST_HEADER_PREFIX);
        self
    }

    /// Adds response headers to log and their data classes for redaction.
    ///
    /// By default, no response header is logged.
    #[must_use]
    pub fn response_header_data_classes(mut self, data_classes: impl IntoIterator<Item = (HeaderName, impl IntoDataClass)>) -> Self {
        for (name, class) in data_classes {
            self.role.response_header_data_classes.insert(name, class.into_data_class());
        }
        self.role.response_header_fields = header_fields(&self.role.response_header_data_classes, RESPONSE_HEADER_PREFIX);
        self
    }

    /// Sets the media types of the request bodies to log, such as `application/json`, and the data class of these
    /// bodies for redaction.
    ///
    /// By default, no request body is logged. If the list is not empty, the middleware also logs all `text/*`,
    /// `application/*+json` and `application/*+xml` bodies. [Bodies](crate#bodies) tells which `Content-Type` values the
    /// types cover.
    ///
    /// # Errors
    ///
    /// Returns an error if an entry is not a media type, such as `json` or `text/*`.
    pub fn log_request_bodies(
        mut self,
        media_types: impl IntoIterator<Item = impl AsRef<str>>,
        data_class: impl IntoDataClass,
    ) -> std::result::Result<Self, MediaTypeError> {
        self.role.request_body_media_types = MediaTypes::parse(media_types)?;
        self.role.request_body_data_class = Some(data_class.into_data_class());
        Ok(self)
    }

    /// Sets the media types of the response bodies to log, such as `application/json`, and the data class of these
    /// bodies for redaction.
    ///
    /// By default, no response body is logged. If the list is not empty, the middleware also logs all `text/*`,
    /// `application/*+json` and `application/*+xml` bodies. [Bodies](crate#bodies) tells which `Content-Type` values the
    /// types cover.
    ///
    /// # Errors
    ///
    /// Returns an error if an entry is not a media type, such as `json` or `text/*`.
    pub fn log_response_bodies(
        mut self,
        media_types: impl IntoIterator<Item = impl AsRef<str>>,
        data_class: impl IntoDataClass,
    ) -> std::result::Result<Self, MediaTypeError> {
        self.role.response_body_media_types = MediaTypes::parse(media_types)?;
        self.role.response_body_data_class = Some(data_class.into_data_class());
        Ok(self)
    }

    /// Sets the number of bytes to log from each body.
    ///
    /// The default is 32 KiB. Values above 1.5 MiB become 1.5 MiB.
    #[must_use]
    pub fn body_size_limit(mut self, limit: usize) -> Self {
        self.role.body_size_limit = limit.min(MAX_BODY_SIZE_LIMIT);
        self
    }

    /// Sets whether the middleware logs the message of each error that the handler or the response body returns, as
    /// `exception.message`.
    ///
    /// The middleware does not redact the message, so the logs can contain personal data from it. The default is
    /// `false`.
    #[must_use]
    pub fn log_exception_messages(mut self, enabled: bool) -> Self {
        self.role.log_exception_messages = enabled;
        self
    }

    /// Replaces the options of the layer with the options of `config`.
    ///
    /// The route resolver, the clock and the body size limit stay. Entries that earlier calls of the methods added, and
    /// that `config` does not name, are removed.
    #[must_use]
    pub fn config(self, config: &ServerConfig) -> Self {
        Self {
            role: Server::new(config, self.role.route_resolver, self.role.body_size_limit),
            ..self
        }
    }
}

impl<S> Layer<S> for TelemetryLayer<Server> {
    type Service = Telemetry<S>;

    fn layer(&self, inner: S) -> Self::Service {
        Telemetry {
            inner,
            sink: self.sink.clone(),
            clock: self.clock.clone(),
            role: Role::Server(Arc::new(self.role.clone())),
        }
    }
}

#[cfg(test)]
mod tests {
    use observed::Sink;

    use crate::Telemetry;

    #[test]
    fn server_debug_output_names_its_type() {
        assert_eq!(
            format!("{:?}", Telemetry::server(Sink::noop()).role),
            "http_telemetry::server::layer::Server { .. }"
        );
    }
}
