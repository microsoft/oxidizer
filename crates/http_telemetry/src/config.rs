// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! The configuration of HTTP telemetry.

use std::any::type_name;
use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::sync::Arc;

use arc_swap::ArcSwap;
use data_privacy::{DataClass, IntoDataClass};
use http::HeaderName;
use templated_uri::BasePath;

use crate::client::Client;
use crate::media_types::{MediaType, MediaTypes};
use crate::server::Server;

/// Changes the configuration of the services that a layer and its clones build, at runtime, without a restart.
///
/// [`TelemetryLayer::config_handle`](crate::TelemetryLayer::config_handle) returns it. Each request uses the
/// configuration that was current when it started, until its last event.
#[derive(Clone)]
pub struct ConfigHandle<R> {
    options: Arc<ArcSwap<R>>,
}

impl<R> ConfigHandle<R> {
    pub(crate) fn new(options: Arc<ArcSwap<R>>) -> Self {
        Self { options }
    }
}

impl ConfigHandle<Server> {
    /// Replaces the configuration with `config`, as the method `config` of a server layer does.
    pub fn update(&self, config: &ServerConfig) {
        self.options.store(Arc::new(self.options.load().with_config(config)));
    }
}

impl ConfigHandle<Client> {
    /// Replaces the configuration with `config`, as the method `config` of a client layer does.
    pub fn update(&self, config: &ClientConfig) {
        self.options.store(Arc::new(self.options.load().with_config(config)));
    }
}

impl<R> fmt::Debug for ConfigHandle<R> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct(type_name::<Self>()).finish_non_exhaustive()
    }
}

/// The configuration of a server layer.
///
/// Each field sets the option of the layer method with the same name. Apply the configuration with the method `config`
/// of a server [`TelemetryLayer`](crate::TelemetryLayer). With the feature `serde`, a service can read it from a
/// file. A field that the file does not name keeps its default, which is the option of
/// [`Telemetry::server`](crate::Telemetry::server). If the file names a header more than once, also in a different
/// letter case, its last entry applies.
#[derive(Debug, Clone, Default, PartialEq)]
#[cfg_attr(any(feature = "serde", test), derive(serde::Serialize, serde::Deserialize), serde(default))]
#[non_exhaustive]
pub struct ServerConfig {
    /// The base paths of the requests that the middleware ignores.
    pub excluded_paths: Vec<BasePath>,
    /// The route parameters to log, with their data classes.
    pub route_parameter_data_classes: BTreeMap<String, DataClass>,
    /// The request headers to log, with their data classes.
    #[cfg_attr(any(feature = "serde", test), serde(with = "header_names"))]
    pub request_header_data_classes: HashMap<HeaderName, DataClass>,
    /// The response headers to log, with their data classes.
    #[cfg_attr(any(feature = "serde", test), serde(with = "header_names"))]
    pub response_header_data_classes: HashMap<HeaderName, DataClass>,
    /// The request bodies to log. With `None`, no request body is logged.
    pub log_request_bodies: Option<BodyLoggingConfig>,
    /// The response bodies to log. With `None`, no response body is logged.
    pub log_response_bodies: Option<BodyLoggingConfig>,
    /// Whether the middleware logs the message of each error as `exception.message`. The middleware does not redact
    /// the message, so the logs can contain personal data from it.
    pub log_exception_messages: bool,
}

/// The configuration of a client layer.
///
/// Each field sets the option of the layer method with the same name. Apply the configuration with the method `config`
/// of a client [`TelemetryLayer`](crate::TelemetryLayer). With the feature `serde`, a service can read it from a
/// file. A field that the file does not name keeps its default, which is the option of
/// [`Telemetry::client`](crate::Telemetry::client). If the file names a header more than once, also in a different
/// letter case, its last entry applies.
#[derive(Debug, Clone, Default, PartialEq)]
#[cfg_attr(any(feature = "serde", test), derive(serde::Serialize, serde::Deserialize), serde(default))]
#[non_exhaustive]
pub struct ClientConfig {
    /// The request headers to log, with their data classes.
    #[cfg_attr(any(feature = "serde", test), serde(with = "header_names"))]
    pub request_header_data_classes: HashMap<HeaderName, DataClass>,
    /// The response headers to log, with their data classes.
    #[cfg_attr(any(feature = "serde", test), serde(with = "header_names"))]
    pub response_header_data_classes: HashMap<HeaderName, DataClass>,
    /// The request bodies to log. With `None`, no request body is logged.
    pub log_request_bodies: Option<BodyLoggingConfig>,
    /// The response bodies to log. With `None`, no response body is logged.
    pub log_response_bodies: Option<BodyLoggingConfig>,
    /// Whether the middleware logs the message of each error as `exception.message`. The middleware does not redact
    /// the message, so the logs can contain personal data from it.
    pub log_exception_messages: bool,
}

/// The request or response bodies to log: their media types and their data class.
///
/// The fields are the arguments of the layer methods `log_request_bodies` and `log_response_bodies`.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(any(feature = "serde", test), derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub struct BodyLoggingConfig {
    /// The media types of the bodies to log. If the list is not empty, the middleware also logs all `text/*`,
    /// `application/*+json` and `application/*+xml` bodies. [Bodies](crate#bodies) tells which `Content-Type` values the
    /// types cover.
    pub media_types: Vec<MediaType>,
    /// The data class of the bodies, for redaction.
    pub data_class: DataClass,
}

impl BodyLoggingConfig {
    /// Creates the configuration of the bodies with `media_types` and `data_class`.
    #[must_use]
    pub fn new(media_types: impl IntoIterator<Item = MediaType>, data_class: impl IntoDataClass) -> Self {
        Self {
            media_types: media_types.into_iter().collect(),
            data_class: data_class.into_data_class(),
        }
    }
}

/// The media types and the data class that a layer keeps for `bodies`. Without `bodies`, the layer logs no body.
pub(crate) fn body_options(bodies: Option<&BodyLoggingConfig>) -> (MediaTypes, Option<DataClass>) {
    match bodies {
        Some(bodies) => (MediaTypes::new(bodies.media_types.iter().cloned()), Some(bodies.data_class.clone())),
        None => (MediaTypes::default(), None),
    }
}

/// Writes and reads the header names of a map as text, because `HeaderName` has no serde support.
#[cfg(any(feature = "serde", test))]
mod header_names {
    use std::collections::HashMap;
    use std::fmt;

    use data_privacy::DataClass;
    use http::HeaderName;
    use serde::de::{Error, MapAccess, Visitor};
    use serde::{Deserializer, Serializer};

    pub(super) fn serialize<S: Serializer>(data_classes: &HashMap<HeaderName, DataClass>, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_map(data_classes.iter().map(|(name, data_class)| (name.as_str(), data_class)))
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<HashMap<HeaderName, DataClass>, D::Error> {
        deserializer.deserialize_map(DataClasses)
    }

    struct DataClasses;

    impl<'de> Visitor<'de> for DataClasses {
        type Value = HashMap<HeaderName, DataClass>;

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("a map from header names to data classes")
        }

        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut data_classes = HashMap::new();
            while let Some((name, data_class)) = map.next_entry::<String, DataClass>()? {
                let Ok(header) = HeaderName::from_bytes(name.as_bytes()) else {
                    return Err(A::Error::custom(format!("'{name}' is not a header name")));
                };
                data_classes.insert(header, data_class);
            }
            Ok(data_classes)
        }
    }
}
