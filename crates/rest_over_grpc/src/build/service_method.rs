// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use super::http_rule::{HttpRule, ScopedTypePath};
use super::route::Route;

/// A single REST RPC registered on a [`ServiceDefinition`](crate::build::ServiceDefinition).
#[derive(Debug, Clone)]
pub(crate) struct ServiceMethod {
    rpc: String,
    pub(super) request_type: ScopedTypePath,
    response_type: String,
    routes: Vec<Route>,
    server_streaming: bool,
    doc: Option<String>,
    enum_fields: Vec<(Vec<String>, ScopedTypePath)>,
    response_body_defaults: Vec<Option<String>>,
    pub(super) query_fields: Option<QueryFields>,
}

/// JSON aliases, message transitions and enum names that look like floats.
/// A missing field name matches a single dynamic map key.
#[derive(Debug, Default, Clone)]
pub(super) struct QueryFields {
    /// (message ID, proto field name, JSON field name), mapping proto to JSON.
    pub(super) aliases: Vec<(usize, String, String)>,
    pub(super) messages: Vec<QueryTransition>,
    /// (message ID, optional field name, enum name, enum number).
    pub(super) values: Vec<(usize, Option<String>, String, i32)>,
}

/// Consumes one query path segment in `source` to reach the `child` message ID.
#[derive(Debug, Clone)]
pub(super) struct QueryTransition {
    pub(super) source: usize,
    pub(super) kind: QueryTransitionKind,
    pub(super) child: usize,
}

impl QueryTransition {
    /// The runtime lookup returns a message ID and whether the next segment is a literal map key.
    pub(super) fn target(&self) -> (usize, bool) {
        (self.child, matches!(self.kind, QueryTransitionKind::NamedMap(_)))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum QueryTransitionKind {
    NamedMessage(String),
    /// The child is a synthetic map entry; its next segment is a literal key.
    NamedMap(String),
    /// Consume any one map key and enter the map's message value.
    MapKeyToMessage,
}

impl ServiceMethod {
    /// Lowers the rule and keeps its response defaults in route order.
    pub(crate) fn new(
        rule: HttpRule,
        request_type: ScopedTypePath,
        response_type: impl Into<String>,
        server_streaming: bool,
        doc: Option<String>,
        query_fields: Option<QueryFields>,
    ) -> Self {
        Self {
            rpc: rule.name().to_owned(),
            enum_fields: rule.enum_path_fields().to_vec(),
            response_body_defaults: rule.response_body_defaults(),
            routes: rule.lower(),
            request_type,
            response_type: response_type.into(),
            server_streaming,
            doc,
            query_fields,
        }
    }

    /// The RPC name this method binds.
    pub(crate) fn rpc(&self) -> &str {
        &self.rpc
    }

    /// The request type as spelled in the service module.
    pub(crate) fn request_type(&self) -> &str {
        match &self.request_type {
            ScopedTypePath::Service(path) | ScopedTypePath::Transcoder(path) => path,
        }
    }

    /// The fully-qualified response message type.
    pub(crate) fn response_type(&self) -> &str {
        &self.response_type
    }

    /// The lowered HTTP routes for this method.
    pub(crate) fn routes(&self) -> &[Route] {
        &self.routes
    }

    /// Whether this RPC is server-streaming (its handler yields a stream).
    pub(crate) fn server_streaming(&self) -> bool {
        self.server_streaming
    }

    /// The RPC's documentation (its proto leading comment), if any.
    pub(crate) fn doc(&self) -> Option<&str> {
        self.doc.as_deref()
    }

    /// The enum-typed path variables (dotted field path, generated Rust enum
    /// type) this method binds.
    pub(crate) fn enum_fields(&self) -> &[(Vec<String>, ScopedTypePath)] {
        &self.enum_fields
    }

    /// The proto3-JSON default literals for each route's `response_body` field,
    /// aligned with [`routes`](Self::routes).
    pub(crate) fn response_body_defaults(&self) -> &[Option<String>] {
        &self.response_body_defaults
    }
}

#[cfg(all(test, not(miri)))]
mod tests {
    use http_path_template::{Grammar, PathTemplate};
    use routerama::HttpMethod;

    use super::*;

    #[test]
    fn accessors_return_method_parts() {
        let template = PathTemplate::parse("/v1/shelves/{shelf}", Grammar::default()).expect("valid path template");
        let rule = HttpRule::new("GetShelf", HttpMethod::GET, template);
        let method = ServiceMethod::new(rule, ScopedTypePath::Service("crate::Req".into()), "crate::Resp", false, None, None);

        assert_eq!(method.rpc(), "GetShelf");
        assert_eq!(method.request_type(), "crate::Req");
        assert_eq!(method.response_type(), "crate::Resp");
        assert_eq!(method.routes().len(), 1);
        assert!(!method.server_streaming());
        assert_eq!(method.doc(), None);
        assert!(method.enum_fields().is_empty());
    }

    #[test]
    fn response_body_defaults_returns_stored_defaults() {
        let template = PathTemplate::parse("/v1/shelves/{shelf}", Grammar::default()).expect("valid path template");
        let rule = HttpRule::new("GetShelf", HttpMethod::GET, template).with_response_body_default(Some("\"\"".to_owned()));
        let method = ServiceMethod::new(rule, ScopedTypePath::Service("crate::Req".into()), "crate::Resp", false, None, None);

        assert_eq!(method.response_body_defaults(), [Some("\"\"".to_owned())]);
    }
}
