// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! The client layer: its configuration and the methods that set it.

use std::borrow::Cow;
use std::error::Error;
use std::sync::Arc;

use data_privacy::{DataClass, IntoDataClass};
use http::{HeaderMap, HeaderName};
use layered::Layer;
use observed::metadata::{FieldDescriptor, LogFieldEntry, MetricFieldEntry};
use observed::{Sink, Text};
use ohno::ErrorLabel;

use crate::body_buffer::{DEFAULT_BODY_SIZE_LIMIT, MAX_BODY_SIZE_LIMIT};
use crate::config::{ClientConfig, body_options};
use crate::header_fields::{HeaderField, REQUEST_HEADER_PREFIX, RESPONSE_HEADER_PREFIX, header_fields};
use crate::media_types::{MediaTypeError, MediaTypes};
use crate::shared::collect_error_labels;
use crate::telemetry::Role;
use crate::{Telemetry, TelemetryLayer};

/// Client-side configuration held by a [`TelemetryLayer`].
///
/// A client sends requests and receives responses. Create its layer with [`Telemetry::client`].
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct Client {
    pub(crate) report_total_duration: bool,
    pub(crate) error_labels: fn(&(dyn Error + 'static)) -> ErrorLabel,
    pub(crate) dimensions: Vec<(FieldDescriptor, Text)>,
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

impl Client {
    fn new(
        config: &ClientConfig,
        report_total_duration: bool,
        error_labels: fn(&(dyn Error + 'static)) -> ErrorLabel,
        dimensions: Vec<(FieldDescriptor, Text)>,
        body_size_limit: usize,
    ) -> Self {
        let request_header_data_classes: HeaderMap<DataClass> = config.request_header_data_classes.clone().into_iter().collect();
        let request_header_fields = header_fields(&request_header_data_classes, REQUEST_HEADER_PREFIX);
        let response_header_data_classes: HeaderMap<DataClass> = config.response_header_data_classes.clone().into_iter().collect();
        let response_header_fields = header_fields(&response_header_data_classes, RESPONSE_HEADER_PREFIX);
        let (request_body_media_types, request_body_data_class) = body_options(config.log_request_bodies.as_ref());
        let (response_body_media_types, response_body_data_class) = body_options(config.log_response_bodies.as_ref());
        Self {
            report_total_duration,
            error_labels,
            dimensions,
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
        }
    }

    pub(crate) fn configured(&self, config: &ClientConfig) -> Self {
        Self::new(
            config,
            self.report_total_duration,
            self.error_labels,
            self.dimensions.clone(),
            self.body_size_limit,
        )
    }
}

impl Telemetry<()> {
    /// Creates a [`Layer::layer`](layered::Layer::layer) whose middleware produces telemetry about outgoing HTTP
    /// requests.
    #[must_use]
    pub fn client(sink: Sink) -> TelemetryLayer<Client> {
        TelemetryLayer::new(
            sink,
            Client::new(
                &ClientConfig::default(),
                false,
                collect_error_labels,
                Vec::new(),
                DEFAULT_BODY_SIZE_LIMIT,
            ),
        )
    }
}

/// Client-only configuration.
impl TelemetryLayer<Client> {
    /// Sets whether the middleware reports a request with all its retries.
    ///
    /// If enabled, the middleware emits the events `http.client.request.total.complete`,
    /// `http.client.request.total.error` and `http.client.request.total.abandoned`, which record the metric
    /// `http.client.request.total_duration`, instead of `http.client.request.complete`, `http.client.request.error`
    /// and `http.client.request.abandoned`. The middleware measures its handler, so put this layer outside retry and
    /// hedging to measure a request with all its retries. The default is `false`.
    ///
    /// # Example
    ///
    /// ```
    /// use http_telemetry::Telemetry;
    /// use observed::Sink;
    ///
    /// # fn build(sink: Sink) {
    /// let layer = Telemetry::client(sink).report_total_duration(true);
    /// # let _ = layer;
    /// # }
    /// ```
    #[must_use]
    pub fn report_total_duration(self, enabled: bool) -> Self {
        self.change(|client| client.report_total_duration = enabled)
    }

    /// Sets the function that gives `error.type` for an error that the handler returns.
    ///
    /// The default function gives the labels of the error and its sources, joined with dots: the label of each
    /// [`HttpError`](http_extensions::HttpError) and the kind of each I/O error.
    #[must_use]
    pub fn error_labels_with(self, labels: fn(&(dyn Error + 'static)) -> ErrorLabel) -> Self {
        self.change(|client| client.error_labels = labels)
    }

    /// Adds request headers to log and their data classes for redaction.
    ///
    /// By default, no request header is logged.
    #[must_use]
    pub fn request_header_data_classes(self, data_classes: impl IntoIterator<Item = (HeaderName, impl IntoDataClass)>) -> Self {
        self.change(|client| {
            for (name, class) in data_classes {
                client.request_header_data_classes.insert(name, class.into_data_class());
            }
            client.request_header_fields = header_fields(&client.request_header_data_classes, REQUEST_HEADER_PREFIX);
        })
    }

    /// Adds response headers to log and their data classes for redaction.
    ///
    /// By default, no response header is logged.
    #[must_use]
    pub fn response_header_data_classes(self, data_classes: impl IntoIterator<Item = (HeaderName, impl IntoDataClass)>) -> Self {
        self.change(|client| {
            for (name, class) in data_classes {
                client.response_header_data_classes.insert(name, class.into_data_class());
            }
            client.response_header_fields = header_fields(&client.response_header_data_classes, RESPONSE_HEADER_PREFIX);
        })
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
        self,
        media_types: impl IntoIterator<Item = impl AsRef<str>>,
        data_class: impl IntoDataClass,
    ) -> std::result::Result<Self, MediaTypeError> {
        let media_types = MediaTypes::parse(media_types)?;
        Ok(self.change(|client| {
            client.request_body_media_types = media_types;
            client.request_body_data_class = Some(data_class.into_data_class());
        }))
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
        self,
        media_types: impl IntoIterator<Item = impl AsRef<str>>,
        data_class: impl IntoDataClass,
    ) -> std::result::Result<Self, MediaTypeError> {
        let media_types = MediaTypes::parse(media_types)?;
        Ok(self.change(|client| {
            client.response_body_media_types = media_types;
            client.response_body_data_class = Some(data_class.into_data_class());
        }))
    }

    /// Sets the number of bytes to log from each body.
    ///
    /// The default is 32 KiB. Values above 1.5 MiB become 1.5 MiB.
    #[must_use]
    pub fn body_size_limit(self, limit: usize) -> Self {
        self.change(|client| client.body_size_limit = limit.min(MAX_BODY_SIZE_LIMIT))
    }

    /// Sets whether the middleware logs the message of each error that the handler returns, as `exception.message`.
    ///
    /// The middleware does not redact the message, so the logs can contain personal data from it. The default is
    /// `false`.
    #[must_use]
    pub fn log_exception_messages(self, enabled: bool) -> Self {
        self.change(|client| client.log_exception_messages = enabled)
    }

    /// Replaces the options of the layer with the options of `config`.
    ///
    /// The clock, the function of [`error_labels_with`](Self::error_labels_with), the value of
    /// [`report_total_duration`](Self::report_total_duration) and the body size limit stay. Entries that earlier calls
    /// of the methods added, and that `config` does not name, are removed.
    #[must_use]
    pub fn config(self, config: &ClientConfig) -> Self {
        self.change(|client| *client = client.configured(config))
    }

    /// Adds the field `key` with `value` to each event of the layer, as a log field and as a metric dimension.
    ///
    /// A second call with the same key replaces the value. The key is not checked against the keys of the other
    /// fields. The method is for `fetch` only, which adds the fields that tell which client sent a request.
    ///
    /// ```
    /// # use http_telemetry::Telemetry;
    /// # use observed::Sink;
    /// let _ = Telemetry::client(Sink::noop()).dimension("http.client.name", "books");
    /// ```
    #[doc(hidden)]
    #[must_use]
    pub fn dimension(self, key: &'static str, value: impl Into<Cow<'static, str>>) -> Self {
        let value = Text::from(value.into());
        self.change(|client| {
            if let Some((_, old_value)) = client.dimensions.iter_mut().find(|(descriptor, _)| descriptor.field_name() == key) {
                *old_value = value;
            } else {
                let descriptor = FieldDescriptor::new(key, Some(LogFieldEntry::new(key)), Some(MetricFieldEntry::dimension(key)));
                client.dimensions.push((descriptor, value));
            }
        })
    }
}

impl<S> Layer<S> for TelemetryLayer<Client> {
    type Service = Telemetry<S>;

    fn layer(&self, inner: S) -> Self::Service {
        Telemetry {
            inner,
            sink: self.sink.clone(),
            clock: self.clock.clone(),
            role: Role::Client(self.options.clone()),
        }
    }
}
