// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::fmt;
use std::sync::Arc;

use http_path_template::{PathTemplate, Segment, Variable};
use prost_reflect::{EnumDescriptor, FieldDescriptor, Kind, MessageDescriptor};
use serde::Serialize;

use super::route::Route;
use super::{RequestBody, ResponseBody};

/// Metadata for the generated OpenAPI document that the `.proto` file doesn't
/// carry.
///
/// Generation derives paths, parameters, request bodies, responses, and
/// component schemas from descriptor-decoded services. It does not add
/// deployment-specific security schemes or tags; post-process the emitted JSON
/// when those are required. Fixed-prefix captures such as `{name=items/*}`
/// appear as `/items/{name}` with a capture-prefix extension on the parameter.
/// Equivalent paths share the first template's parameter names. The primary
/// operation uses the RPC name. Additional bindings append `.2`, `.3`, and
/// so on in declaration order. RPC names shared by multiple services in one
/// document are prefixed with the full service name. These rules also apply
/// to omitted operations.
/// Operations with unsupported HTTP methods, unnamed wildcards or
/// multi-segment captures are excluded from `paths` and recorded in the
/// `x-rest-over-grpc-omitted-operations` document extension.
///
/// # Examples
///
/// ```
/// use rest_over_grpc::build::OpenApiInfo;
///
/// let info = OpenApiInfo::new("Library", "v1").add_server("https://api.example.test");
/// assert_eq!(info.title(), "Library");
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenApiInfo {
    title: String,
    version: String,
    servers: Vec<String>,
}

impl OpenApiInfo {
    /// Creates document metadata with the given `title` and `version`.
    #[must_use]
    pub fn new(title: impl Into<String>, version: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            version: version.into(),
            servers: Vec::new(),
        }
    }

    /// Adds a server base URL to the document's `servers` list.
    #[must_use]
    pub fn add_server(mut self, url: impl Into<String>) -> Self {
        self.servers.push(url.into());
        self
    }

    /// The document title.
    #[must_use]
    pub fn title(&self) -> &str {
        &self.title
    }

    /// The document version.
    #[must_use]
    pub fn version(&self) -> &str {
        &self.version
    }

    /// The configured server base URLs.
    #[must_use]
    pub fn servers(&self) -> &[String] {
        &self.servers
    }
}

/// Accumulates the paths and component schemas for one service's OpenAPI
/// document, carried on a [`ServiceDefinition`](crate::build::ServiceDefinition) when it
/// is decoded from a descriptor.
#[derive(Default, Clone, Debug)]
pub(crate) struct Builder {
    service: Arc<str>,
    paths: BTreeMap<String, BTreeMap<String, Operation>>,
    path_names: PathNames,
    schemas: BTreeMap<String, Schema>,
    omitted_operations: Vec<OmittedOperation>,
    conflicting_operation: Option<Box<OperationConflict>>,
}

#[derive(Clone, Debug)]
struct OperationConflict {
    verb: String,
    canonical_path: String,
    first: Binding,
    second: Binding,
}

impl fmt::Display for OperationConflict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "conflicting OpenAPI operation {} {}: {} and {}",
            self.verb, self.canonical_path, self.first, self.second
        )
    }
}

impl std::error::Error for OperationConflict {}

#[derive(Clone, Debug, Serialize)]
struct Binding {
    #[serde(skip)]
    service: Arc<str>,
    #[serde(rename = "operationId")]
    id: String,
    #[serde(skip)]
    index: usize,
    path: String,
}

impl Binding {
    fn serialize_id<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.id)
    }
}

impl fmt::Display for Binding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{} ({})", self.service, self.id, self.path)
    }
}

#[derive(Debug)]
struct SchemaConflict(String);

impl fmt::Display for SchemaConflict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "conflicting OpenAPI schema {}", self.0)
    }
}

impl std::error::Error for SchemaConflict {}

#[derive(Clone, Debug, Serialize)]
struct OmittedOperation {
    #[serde(flatten)]
    binding: Binding,
    method: String,
    reason: &'static str,
}

/// The loop-invariant filtering context threaded through
/// [`Builder::collect_query`]: the proto-name paths already bound as path
/// parameters (excluded from the query) and the single body field (if any).
struct QueryFilter<'a> {
    path_fields: &'a [Vec<String>],
    body_field: Option<&'a str>,
}

impl Builder {
    pub(super) fn for_service(service: &str) -> Self {
        Self {
            service: service.into(),
            ..Self::default()
        }
    }

    /// Adds one route as an OpenAPI operation, collecting any referenced schemas.
    pub(super) fn add_operation(
        &mut self,
        route: &Route,
        input: &MessageDescriptor,
        output: &MessageDescriptor,
        streaming: bool,
        index: usize,
    ) {
        let method = route.method().as_str();
        let omission = if !matches!(method, "GET" | "PUT" | "POST" | "DELETE" | "OPTIONS" | "HEAD" | "PATCH" | "TRACE") {
            // Router tokens are case-sensitive. Keep differently cased omitted methods distinguishable.
            Some((method.to_owned(), "OpenAPI 3.1 does not support this HTTP method"))
        } else if route.template().segments().iter().any(|segment| match segment {
            Segment::Literal(_) => false,
            Segment::Variable(variable) => !representable_capture(variable),
            _ => true,
        }) {
            Some((
                method.to_ascii_lowercase(),
                "OpenAPI path parameters cannot capture multiple segments or unnamed wildcards",
            ))
        } else {
            None
        };
        let binding = Binding {
            service: Arc::clone(&self.service),
            id: route.rpc().to_owned(),
            index,
            path: route.pattern().to_owned(),
        };
        if let Some((method, reason)) = omission {
            self.omitted_operations.push(OmittedOperation { binding, method, reason });
            return;
        }
        let parameters = self.parameters(route, input);
        let request_body = self.request_body(route, input);
        let responses = self.responses(route, output, streaming);

        let operation = Operation {
            binding,
            parameters,
            request_body,
            responses,
        };

        self.insert_operation(&openapi_path(&route.template()), &method.to_ascii_lowercase(), operation);
    }

    fn insert_operation(&mut self, path: &str, verb: &str, mut operation: Operation) {
        let canonical = self.path_names.resolve(path);
        let slot = match self.paths.entry(canonical.to_owned()).or_default().entry(verb.to_owned()) {
            Entry::Vacant(slot) => slot,
            Entry::Occupied(existing) => {
                self.conflicting_operation.get_or_insert_with(|| {
                    Box::new(OperationConflict {
                        verb: verb.to_owned(),
                        canonical_path: canonical.to_owned(),
                        first: existing.get().binding.clone(),
                        second: operation.binding,
                    })
                });
                return;
            }
        };
        // #[gamma::skip(cond.always_true, reason = "Reassigning the original capture names only repeats work")]
        if canonical != path {
            let parameters = operation.parameters.iter_mut().filter(|p| p.location == "path");
            // Both sequences have one item per rendered capture, left to right. Canonicalization
            // preserves capture positions, so keep this order until the names have been paired.
            for (parameter, name) in parameters.zip(capture_names(canonical)) {
                name.clone_into(&mut parameter.name);
            }
        }
        slot.insert(operation);
    }

    /// Builds the path and query parameters for a route.
    fn parameters(&mut self, route: &Route, input: &MessageDescriptor) -> Vec<Parameter> {
        let template = route.template();
        let path_fields = template_field_paths(&template);
        let mut parameters = Vec::new();

        for variable in template.segments().iter().filter_map(|segment| match segment {
            Segment::Variable(variable) => Some(variable),
            _ => None,
        }) {
            let parts: Vec<_> = variable.segments().collect();
            let Some(position) = parts.iter().position(|part| *part == Segment::Single) else {
                continue;
            };
            let field_path: Vec<_> = variable.field_path().split('.').map(str::to_owned).collect();
            let schema = self
                .resolve_field(input, &field_path)
                .unwrap_or_else(|| Schema::scalar("string", None));
            // #[gamma::skip(range.exclusive_to_inclusive, reason = "position identifies a Single segment, and capture_literal filters Single out, so including it adds no literal")]
            let prefix = parts[..position].iter().filter_map(capture_literal).collect::<Vec<_>>().join("/");
            let suffix = parts[position..].iter().filter_map(capture_literal).collect::<Vec<_>>().join("/");
            parameters.push(Parameter {
                name: field_path.join("."),
                location: "path",
                required: true,
                schema,
                capture_prefix: (!prefix.is_empty()).then(|| format!("{prefix}/")),
                capture_suffix: (!suffix.is_empty()).then(|| format!("/{suffix}")),
            });
        }

        // Query parameters are the remaining leaf fields. A whole-body binding
        // leaves none; a single body field excludes that field's subtree.
        let body_field = match route.body() {
            RequestBody::Whole => return parameters,
            RequestBody::Field(field) => Some(field.as_str()),
            RequestBody::None => None,
        };
        let filter = QueryFilter {
            path_fields: &path_fields,
            body_field,
        };
        self.collect_query(input, &[], &[], &filter, &mut parameters, &[input.full_name().to_owned()]);
        parameters
    }

    /// Recursively collects query parameters from `message`, tracking both the
    /// proto-name path (for exclusion) and the json-name path (for the emitted
    /// parameter name). `visited` is the chain of message full-names from the
    /// root request message down to (and including) `message`; a nested singular
    /// message already on that chain is a cycle and is not expanded (a recursive
    /// message has no finite query-parameter form), which keeps this terminating.
    fn collect_query(
        &mut self,
        message: &MessageDescriptor,
        proto_prefix: &[String],
        json_prefix: &[String],
        filter: &QueryFilter<'_>,
        parameters: &mut Vec<Parameter>,
        visited: &[String],
    ) {
        for field in message.fields() {
            let mut proto_path = proto_prefix.to_vec();
            proto_path.push(field.name().to_owned());

            if filter.path_fields.contains(&proto_path) {
                continue;
            }
            if proto_prefix.is_empty() && filter.body_field == Some(field.json_name()) {
                continue;
            }

            if field.is_map() {
                continue;
            }

            let mut json_path = json_prefix.to_vec();
            json_path.push(field.json_name().to_owned());

            let schema = match field.kind() {
                Kind::Message(nested) => {
                    let Some(schema) = well_known_schema(nested.full_name()) else {
                        // Only singular messages can expand into dotted query parameters.
                        if field.is_list() {
                            continue;
                        }
                        if
                        // #[gamma::skip(cond.always_false, iter.any_to_all, tag = "outofmem", reason = "November 4 campaign: this mutation exceeded the memory limit")]
                        visited.iter().any(|name| name == nested.full_name()) {
                            // #[gamma::skip(loop.delete_continue, tag = "outofmem", reason = "November 4 campaign: this mutation exceeded the memory limit")]
                            continue;
                        }
                        let mut next_visited = visited.to_vec();
                        // #[gamma::skip(stmt.delete_call, tag = "outofmem", reason = "November 4 campaign: this mutation exceeded the memory limit")]
                        next_visited.push(nested.full_name().to_owned());
                        self.collect_query(&nested, &proto_path, &json_path, filter, parameters, &next_visited);
                        continue;
                    };
                    schema
                }
                kind => self.kind_schema(kind),
            };

            parameters.push(Parameter {
                name: json_path.join("."),
                location: "query",
                required: false,
                schema: if field.is_list() { Schema::array(schema) } else { schema },
                capture_prefix: None,
                capture_suffix: None,
            });
        }
    }

    /// Builds the request body object for a route, if any.
    fn request_body(&mut self, route: &Route, input: &MessageDescriptor) -> Option<RequestBodyObject> {
        let schema = match route.body() {
            RequestBody::None => return None,
            RequestBody::Whole => self.message_schema(input),
            RequestBody::Field(field) => {
                let field_desc = input
                    .get_field_by_name(field.as_str())
                    .or_else(|| input.get_field_by_json_name(field.as_str()))
                    .expect("body field is validated to exist on the request message by read_http_rule");
                self.field_schema(&field_desc)
            }
        };
        Some(RequestBodyObject {
            required: true,
            content: MediaType::json(schema),
        })
    }

    /// Builds the responses map for a route: a `200` and a `default` error.
    fn responses(&mut self, route: &Route, output: &MessageDescriptor, streaming: bool) -> BTreeMap<String, ResponseObject> {
        let payload = match route.response_body() {
            ResponseBody::Whole => self.message_schema(output),
            ResponseBody::Field(field) => {
                let field_desc = output
                    .get_field_by_json_name(field.as_str())
                    .expect("read_http_rule replaces the selected response field with its canonical JSON name");
                let schema = self.field_schema(&field_desc);
                if field_desc.supports_presence() { schema.or_null() } else { schema }
            }
        };

        let (schema, description) = if streaming {
            (
                Schema::array(payload),
                "Server-streamed responses (a JSON array by default; NDJSON or SSE via Accept).",
            )
        } else {
            (payload, "Successful response.")
        };

        let mut responses = BTreeMap::new();
        responses.insert(
            "200".to_owned(),
            ResponseObject {
                description,
                content: MediaType::json(schema),
            },
        );
        responses.insert(
            "default".to_owned(),
            ResponseObject {
                description: "An error, as a gRPC status mapped to an HTTP status.",
                content: MediaType::json(self.status_ref()),
            },
        );
        responses
    }

    /// Resolves a (proto-name) field path against `message` to the leaf field's
    /// schema, or `None` if any segment is missing.
    fn resolve_field(&mut self, message: &MessageDescriptor, field_path: &[String]) -> Option<Schema> {
        let (last, parents) = field_path.split_last()?;
        let mut current = message.clone();
        for segment in parents {
            let field = current.fields().find(|candidate| candidate.name() == segment)?;
            match field.kind() {
                Kind::Message(nested) => current = nested,
                _ => return None,
            }
        }
        let field = current.fields().find(|candidate| candidate.name() == last)?;
        Some(self.field_schema(&field))
    }

    /// The schema for a field, accounting for `repeated` and `map` cardinality.
    fn field_schema(&mut self, field: &FieldDescriptor) -> Schema {
        if field.is_map()
            && let Kind::Message(entry) = field.kind()
        {
            let value = entry.map_entry_value_field();
            return Schema::map(self.kind_schema(value.kind()));
        }
        let base = self.kind_schema(field.kind());
        if field.is_list() { Schema::array(base) } else { base }
    }

    /// The schema for a single (non-repeated, non-map) protobuf kind.
    fn kind_schema(&mut self, kind: Kind) -> Schema {
        match kind {
            Kind::Double => Schema::scalar("number", Some("double")),
            Kind::Float => Schema::scalar("number", Some("float")),
            Kind::Int32 | Kind::Sint32 | Kind::Sfixed32 => Schema::scalar("integer", Some("int32")),
            Kind::Uint32 | Kind::Fixed32 => Schema::scalar("integer", Some("uint32")),
            Kind::Int64 | Kind::Sint64 | Kind::Sfixed64 => Schema::scalar("string", Some("int64")),
            Kind::Uint64 | Kind::Fixed64 => Schema::scalar("string", Some("uint64")),
            Kind::Bool => Schema::scalar("boolean", None),
            Kind::String => Schema::scalar("string", None),
            Kind::Bytes => Schema::scalar("string", Some("byte")),
            Kind::Message(message) => self.message_schema(&message),
            Kind::Enum(enumeration) => self.enum_ref(&enumeration),
        }
    }

    /// Inlines well-known JSON shapes and references other messages by name.
    fn message_schema(&mut self, message: &MessageDescriptor) -> Schema {
        if let Some(schema) = well_known_schema(message.full_name()) {
            return schema;
        }
        let name = message.full_name().to_owned();
        if !self.schemas.contains_key(&name) {
            // Insert a placeholder first so recursive references resolve.
            self.schemas.insert(name.clone(), Schema::default());
            let built = self.build_message(message);
            self.schemas.insert(name.clone(), built);
        }
        Schema::reference(&name)
    }

    /// Builds the object schema for a message from its fields.
    fn build_message(&mut self, message: &MessageDescriptor) -> Schema {
        let mut properties = BTreeMap::new();
        for field in message.fields() {
            properties.insert(field.json_name().to_owned(), self.field_schema(&field));
        }
        Schema::object(properties)
    }

    /// Returns a `$ref` to `enumeration`'s component schema, building it on first use.
    fn enum_ref(&mut self, enumeration: &EnumDescriptor) -> Schema {
        let name = enumeration.full_name().to_owned();
        if !self.schemas.contains_key(&name) {
            let values = enumeration.values().map(|value| value.name().to_owned()).collect();
            self.schemas.insert(name.clone(), Schema::enumeration(values));
        }
        Schema::reference(&name)
    }

    /// Returns a `$ref` to the shared error `Status` schema, building it once.
    ///
    /// The schema mirrors `google.rpc.Status` — the message the transcoder maps
    /// a gRPC error into — including its `details`. Keying it by the proto
    /// full-name (as message and enum schemas are) keeps it from colliding with
    /// a user-defined message that happens to be named `Status`.
    fn status_ref(&mut self) -> Schema {
        let name = "google.rpc.Status";
        if !self.schemas.contains_key(name) {
            let mut properties = BTreeMap::new();
            properties.insert("code".to_owned(), Schema::scalar("integer", Some("int32")));
            properties.insert("message".to_owned(), Schema::scalar("string", None));
            properties.insert("details".to_owned(), Schema::array(Schema::default()));
            self.schemas.insert(name.to_owned(), Schema::object(properties));
        }
        Schema::reference(name)
    }

    /// Combine service models before assigning document-wide operation IDs.
    pub(super) fn merge(&mut self, other: &Self) -> std::io::Result<()> {
        self.validate()?;
        other.validate()?;
        for (name, schema) in &other.schemas {
            if let Some(existing) = self.schemas.get(name)
                && existing != schema
            {
                return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, SchemaConflict(name.clone())));
            }
        }
        for (path, methods) in &other.paths {
            for (verb, operation) in methods {
                self.insert_operation(path, verb, operation.clone());
            }
        }
        self.validate()?;
        for (name, schema) in &other.schemas {
            // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "Preflight proved shared schemas identical; replacing one only clones it again")]
            if !self.schemas.contains_key(name) {
                self.schemas.insert(name.clone(), schema.clone());
            }
        }
        self.omitted_operations.extend_from_slice(&other.omitted_operations);
        Ok(())
    }

    fn finish(mut self, info: &OpenApiInfo) -> Document {
        let emitted = self.paths.values_mut().flat_map(BTreeMap::values_mut).map(|op| &mut op.binding);
        let omitted = self.omitted_operations.iter_mut().map(|op| &mut op.binding);
        assign_operation_ids(emitted.chain(omitted));
        Document {
            openapi: "3.1.0",
            info: Info {
                title: info.title().to_owned(),
                version: info.version().to_owned(),
            },
            servers: info.servers().iter().map(|url| Server { url: url.clone() }).collect(),
            paths: self.paths,
            components: Components { schemas: self.schemas },
            omitted_operations: self.omitted_operations,
        }
    }

    /// Renders the accumulated document to pretty-printed JSON, using `info` for
    /// the title, version, and servers. Borrows `self` so a stored builder can be
    /// rendered repeatedly (e.g. per generator configuration).
    pub(crate) fn render(&self, info: &OpenApiInfo) -> std::io::Result<String> {
        self.clone().into_json(info)
    }

    pub(super) fn into_json(self, info: &OpenApiInfo) -> std::io::Result<String> {
        self.validate()?;
        Ok(render(&self.finish(info)))
    }

    pub(crate) fn validate(&self) -> std::io::Result<()> {
        if let Some(conflict) = self.conflicting_operation.as_deref() {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, conflict.clone()));
        }
        Ok(())
    }
}

/// OpenAPI compares templates by literal text and capture positions, not names.
#[derive(Default, Clone, Debug)]
struct PathNames(BTreeMap<String, String>);

impl PathNames {
    fn resolve<'a>(&'a mut self, path: &'a str) -> &'a str {
        let Some((prefix, captures)) = path.split_once('{') else {
            return path;
        };
        let mut shape = prefix.to_owned();
        for capture in captures.split('{') {
            shape.push_str("{}");
            let (_, suffix) = capture
                .split_once('}')
                .expect("rendered OpenAPI captures always have a closing brace");
            shape.push_str(suffix);
        }
        self.0.entry(shape).or_insert_with(|| path.to_owned())
    }
}

fn capture_names(path: &str) -> impl Iterator<Item = &str> {
    path.split('{').filter_map(|capture| capture.split_once('}').map(|(name, _)| name))
}

/// Path order must not let an alias take the primary's ID. A dot cannot
/// occur in a proto RPC name, so numeric suffixes cannot shadow another RPC.
fn assign_operation_ids<'a>(bindings: impl Iterator<Item = &'a mut Binding>) {
    let mut by_rpc = BTreeMap::<String, Vec<&mut Binding>>::new();
    for binding in bindings {
        by_rpc.entry(binding.id.clone()).or_default().push(binding);
    }
    for (rpc, group) in by_rpc {
        let qualify = group.iter().any(|binding| binding.service != group[0].service);
        for binding in group {
            if qualify {
                binding.id = format!("{}.{rpc}", binding.service);
            }
            if binding.index != 0 {
                binding.id.push('.');
                binding.id.push_str(&(binding.index + 1).to_string());
            }
        }
    }
}

/// Serializes a document to pretty-printed JSON.
///
/// The OpenAPI model is composed entirely of strings, numbers, booleans, and
/// maps/vectors of the same, none of which can fail to serialize, so this never
/// returns an error.
fn render(document: &Document) -> String {
    serde_json::to_string_pretty(document).expect("the OpenAPI model always serializes to JSON")
}

/// Returns the inline schema for a `google.protobuf.*` well-known type, or
/// `None` if `full_name` is not a specially-mapped well-known type.
fn well_known_schema(full_name: &str) -> Option<Schema> {
    let schema = match full_name {
        "google.protobuf.Timestamp" => Schema::scalar("string", Some("date-time")),
        "google.protobuf.Duration" | "google.protobuf.FieldMask" | "google.protobuf.StringValue" => Schema::scalar("string", None),
        "google.protobuf.DoubleValue" => Schema::float_wrapper("double"),
        "google.protobuf.FloatValue" => Schema::float_wrapper("float"),
        "google.protobuf.Int32Value" => Schema::scalar("integer", Some("int32")),
        "google.protobuf.UInt32Value" => Schema::scalar("integer", Some("uint32")),
        "google.protobuf.Int64Value" => Schema::scalar("string", Some("int64")),
        "google.protobuf.UInt64Value" => Schema::scalar("string", Some("uint64")),
        "google.protobuf.BoolValue" => Schema::scalar("boolean", None),
        "google.protobuf.BytesValue" => Schema::scalar("string", Some("byte")),
        "google.protobuf.Struct" | "google.protobuf.Empty" | "google.protobuf.Any" => Schema::scalar("object", None),
        "google.protobuf.ListValue" => Schema::array(Schema::default()),
        "google.protobuf.Value" => Schema::default(),
        _ => return None,
    };
    Some(schema)
}

/// A single-segment capture surrounded by fixed literal segments (or an
/// entirely literal expansion) can be represented by an OpenAPI path template.
fn representable_capture(variable: &Variable<'_>) -> bool {
    let mut seen_single = false;
    for segment in variable.segments() {
        match segment {
            Segment::Literal(_) => {}
            Segment::Single if !seen_single => seen_single = true,
            _ => return false,
        }
    }
    true
}

#[cfg_attr(coverage_nightly, coverage(off))] // Non-literal affixes are rejected by representable_capture.
fn capture_literal<'a>(part: &Segment<'a>) -> Option<&'a str> {
    match part {
        Segment::Literal(literal) => Some(*literal),
        _ => None,
    }
}

/// Reconstructs the OpenAPI path string from a representable path template.
#[cfg_attr(coverage_nightly, coverage(off))]
fn openapi_path(template: &PathTemplate<'_>) -> String {
    let mut path = String::from("/");
    for (index, segment) in template.segments().iter().enumerate() {
        if index > 0 {
            path.push('/');
        }
        match segment {
            Segment::Literal(literal) => path.push_str(literal),
            Segment::Variable(variable) => {
                for (index, part) in variable.segments().enumerate() {
                    if index > 0 {
                        path.push('/');
                    }
                    match part {
                        Segment::Literal(literal) => path.push_str(literal),
                        Segment::Single => {
                            path.push('{');
                            path.push_str(variable.field_path());
                            path.push('}');
                        }
                        _ => unreachable!("unrepresentable captures are omitted before rendering"),
                    }
                }
            }
            _ => unreachable!("unnamed wildcards are omitted before rendering"),
        }
    }
    if let Some(verb) = template.verb() {
        path.push(':');
        path.push_str(verb);
    }
    path
}

/// The proto-name field paths captured by a template's variables.
fn template_field_paths(template: &PathTemplate<'_>) -> Vec<Vec<String>> {
    template
        .segments()
        .iter()
        .filter_map(|segment| match segment {
            Segment::Variable(variable) => Some(variable.field_path().split('.').map(str::to_owned).collect()),
            _ => None,
        })
        .collect()
}

#[derive(Serialize)]
struct Document {
    openapi: &'static str,
    info: Info,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    servers: Vec<Server>,
    paths: BTreeMap<String, BTreeMap<String, Operation>>,
    components: Components,
    #[serde(rename = "x-rest-over-grpc-omitted-operations", skip_serializing_if = "Vec::is_empty")]
    omitted_operations: Vec<OmittedOperation>,
}

#[derive(Serialize)]
struct Info {
    title: String,
    version: String,
}

#[derive(Serialize)]
struct Server {
    url: String,
}

#[derive(Serialize)]
struct Components {
    schemas: BTreeMap<String, Schema>,
}

#[derive(Serialize, Clone, Debug)]
struct Operation {
    #[serde(rename = "operationId", serialize_with = "Binding::serialize_id")]
    binding: Binding,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    parameters: Vec<Parameter>,
    #[serde(rename = "requestBody", skip_serializing_if = "Option::is_none")]
    request_body: Option<RequestBodyObject>,
    responses: BTreeMap<String, ResponseObject>,
}

#[derive(Serialize, Clone, Debug)]
struct Parameter {
    name: String,
    #[serde(rename = "in")]
    location: &'static str,
    required: bool,
    schema: Schema,
    #[serde(rename = "x-rest-over-grpc-capture-prefix", skip_serializing_if = "Option::is_none")]
    capture_prefix: Option<String>,
    #[serde(rename = "x-rest-over-grpc-capture-suffix", skip_serializing_if = "Option::is_none")]
    capture_suffix: Option<String>,
}

#[derive(Serialize, Clone, Debug)]
struct RequestBodyObject {
    required: bool,
    content: BTreeMap<String, MediaType>,
}

#[derive(Serialize, Clone, Debug)]
struct ResponseObject {
    description: &'static str,
    content: BTreeMap<String, MediaType>,
}

#[derive(Serialize, Clone, Debug)]
struct MediaType {
    schema: Schema,
}

impl MediaType {
    fn json(schema: Schema) -> BTreeMap<String, Self> {
        let mut content = BTreeMap::new();
        content.insert("application/json".to_owned(), Self { schema });
        content
    }
}

#[derive(Serialize, Default, Clone, Debug, PartialEq, Eq)]
struct Schema {
    #[serde(rename = "$ref", skip_serializing_if = "Option::is_none")]
    reference: Option<String>,
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    ty: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    format: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    items: Option<Box<Self>>,
    #[serde(rename = "additionalProperties", skip_serializing_if = "Option::is_none")]
    additional_properties: Option<Box<Self>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    properties: Option<BTreeMap<String, Self>>,
    #[serde(rename = "enum", skip_serializing_if = "Option::is_none")]
    enum_values: Option<Vec<String>>,
    #[serde(rename = "anyOf", skip_serializing_if = "Vec::is_empty")]
    any_of: Vec<Self>,
}

impl Schema {
    fn float_wrapper(format: &'static str) -> Self {
        Self {
            any_of: vec![
                Self::scalar("number", Some(format)),
                Self::enumeration(vec!["NaN".into(), "Infinity".into(), "-Infinity".into()]),
            ],
            ..Self::default()
        }
    }

    fn or_null(self) -> Self {
        Self {
            any_of: vec![self, Self::scalar("null", None)],
            ..Self::default()
        }
    }

    fn scalar(ty: &'static str, format: Option<&'static str>) -> Self {
        Self {
            ty: Some(ty),
            format,
            ..Self::default()
        }
    }

    fn array(items: Self) -> Self {
        Self {
            ty: Some("array"),
            items: Some(Box::new(items)),
            ..Self::default()
        }
    }

    fn map(value: Self) -> Self {
        Self {
            ty: Some("object"),
            additional_properties: Some(Box::new(value)),
            ..Self::default()
        }
    }

    fn object(properties: BTreeMap<String, Self>) -> Self {
        Self {
            ty: Some("object"),
            properties: Some(properties),
            ..Self::default()
        }
    }

    fn enumeration(values: Vec<String>) -> Self {
        Self {
            ty: Some("string"),
            enum_values: Some(values),
            ..Self::default()
        }
    }

    fn reference(name: &str) -> Self {
        Self {
            reference: Some(format!("#/components/schemas/{name}")),
            ..Self::default()
        }
    }
}

#[cfg(test)]
mod model_tests {
    use serde_json::Value;

    use super::*;

    #[test]
    fn path_identity_preserves_capture_positions_and_literal_suffixes() {
        let mut paths = PathNames::default();
        for path in ["/a/{id}/b", "/a//b", "/a/{id}/c", "/a//b{id}", "/a/{id}/b{key}"] {
            assert_eq!(paths.resolve(path), path);
        }
        assert_eq!(paths.resolve("/a/{other}/b"), "/a/{id}/b");
        assert_eq!(paths.resolve("/a//b{other}"), "/a//b{id}");
        assert_eq!(paths.resolve("/a/{x}/b{y}"), "/a/{id}/b{key}");

        // A literal segment must not be mistaken for a capture in the other position.
        assert_eq!(paths.resolve("/a/{id}/xyzzy"), "/a/{id}/xyzzy");
        assert_eq!(paths.resolve("/a/xyzzy/{id}"), "/a/xyzzy/{id}");
    }

    fn operation(service: &str, id: &str, path: &str) -> Operation {
        Operation {
            binding: Binding {
                service: service.into(),
                id: id.into(),
                index: 0,
                path: path.into(),
            },
            parameters: Vec::new(),
            request_body: None,
            responses: BTreeMap::new(),
        }
    }

    #[test]
    fn conflict_preserves_both_original_bindings_after_path_canonicalization() {
        let mut first = Builder::default();
        first.insert_operation("/pets/{id}", "put", operation("Pets", "Update", "/pets/{id}"));
        first.insert_operation("/pets/{key}", "get", operation("Pets", "Fetch", "/{key=pets/*}"));
        let mut second = Builder::default();
        second.insert_operation("/pets/{ref}", "delete", operation("Store", "Remove", "/pets/{ref}"));
        second.insert_operation("/pets/{name}", "get", operation("Store", "Lookup", "/pets/{name}"));

        let error = first.merge(&second).unwrap_err();
        let conflict = error.get_ref().unwrap().downcast_ref::<OperationConflict>().unwrap();
        assert_eq!(
            conflict.to_string(),
            "conflicting OpenAPI operation get /pets/{id}: Pets.Fetch (/{key=pets/*}) and Store.Lookup (/pets/{name})"
        );
    }

    #[test]
    fn merged_services_share_identical_schemas_and_keep_omissions_in_order() {
        let mut module = Builder::default();
        module.insert_operation("/items", "get", operation("Catalog", "Lookup", "/items"));
        for name in ["A", "B"] {
            let mut service = Builder::default();
            service.schemas.insert(name.into(), Schema::default());
            service.schemas.insert("R".into(), Schema::scalar("string", None));
            service.omitted_operations.push(OmittedOperation {
                binding: Binding {
                    service: name.into(),
                    id: "Lookup".into(),
                    index: 0,
                    path: format!("/{name}/{{p=**}}"),
                },
                method: "get".into(),
                reason: "wildcard",
            });
            module.merge(&service).unwrap();
        }
        module.merge(&Builder::default()).unwrap();
        let json: Value = serde_json::from_str(&module.render(&OpenApiInfo::new("Test", "v1")).unwrap()).unwrap();
        assert_eq!(
            json["components"]["schemas"],
            serde_json::json!({"A": {}, "B": {}, "R": {"type":"string"}})
        );
        let omitted = json["x-rest-over-grpc-omitted-operations"].as_array().unwrap();
        assert_eq!(omitted.len(), 2);
        assert_eq!(json["paths"]["/items"]["get"]["operationId"], "Catalog.Lookup");
        assert_eq!(omitted[0]["operationId"], "A.Lookup");
        assert_eq!(omitted[1]["operationId"], "B.Lookup");
        assert_eq!(omitted[0]["path"], "/A/{p=**}");
        assert_eq!(omitted[1]["path"], "/B/{p=**}");

        let mut conflict = Builder::default();
        conflict.schemas.insert("C".into(), Schema::default());
        conflict.schemas.insert("R".into(), Schema::scalar("integer", None));
        conflict.insert_operation("/incoming", "get", operation("Incoming", "Fetch", "/incoming"));
        let error = module.merge(&conflict).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
        assert!(error.get_ref().unwrap().is::<SchemaConflict>());
        assert!(error.to_string().contains("schema R"));
        let after: Value = serde_json::from_str(&module.render(&OpenApiInfo::new("Test", "v1")).unwrap()).unwrap();
        assert_eq!(after, json);
    }

    #[test]
    fn status_reference_preserves_an_existing_schema() {
        let mut builder = super::Builder::default();
        builder.schemas.insert(
            "google.rpc.Status".to_owned(),
            super::Schema::scalar("string", Some("cached-status")),
        );
        let before = serde_json::to_value(&builder.schemas).unwrap();
        for _ in 0..2 {
            assert_eq!(
                serde_json::to_value(builder.status_ref()).unwrap(),
                serde_json::json!({"$ref":"#/components/schemas/google.rpc.Status"})
            );
            assert_eq!(serde_json::to_value(&builder.schemas).unwrap(), before);
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;
    use crate::build::{DescriptorOptions, Generator, ServiceDefinition};

    #[test]
    fn message_and_enum_cache_hits_retain_the_exact_preexisting_schema() {
        use prost_types::{DescriptorProto, EnumDescriptorProto, EnumValueDescriptorProto, FileDescriptorProto, FileDescriptorSet};
        let pool = prost_reflect::DescriptorPool::from_file_descriptor_set(FileDescriptorSet {
            file: vec![FileDescriptorProto {
                name: Some("cached.proto".into()),
                package: Some("cached".into()),
                message_type: vec![DescriptorProto {
                    name: Some("Message".into()),
                    ..Default::default()
                }],
                enum_type: vec![EnumDescriptorProto {
                    name: Some("Choice".into()),
                    value: vec![EnumValueDescriptorProto {
                        name: Some("FIRST".into()),
                        number: Some(0),
                        ..Default::default()
                    }],
                    ..Default::default()
                }],
                ..Default::default()
            }],
        })
        .unwrap();
        let mut builder = Builder::default();
        builder
            .schemas
            .insert("cached.Message".into(), Schema::scalar("string", Some("message-sentinel")));
        builder
            .schemas
            .insert("cached.Choice".into(), Schema::scalar("integer", Some("enum-sentinel")));
        let before = serde_json::to_value(&builder.schemas).unwrap();
        for _ in 0..2 {
            let message = builder.message_schema(&pool.get_message_by_name("cached.Message").unwrap());
            let enumeration = builder.enum_ref(&pool.get_enum_by_name("cached.Choice").unwrap());
            assert_eq!(
                serde_json::to_value(message).unwrap(),
                serde_json::json!({"$ref":"#/components/schemas/cached.Message"})
            );
            assert_eq!(
                serde_json::to_value(enumeration).unwrap(),
                serde_json::json!({"$ref":"#/components/schemas/cached.Choice"})
            );
            assert_eq!(serde_json::to_value(&builder.schemas).unwrap(), before);
        }
    }

    #[test]
    fn body_field_exclusion_applies_only_at_the_request_root() {
        use prost_types::field_descriptor_proto::{Label, Type};
        use prost_types::{DescriptorProto, FieldDescriptorProto, FileDescriptorProto, FileDescriptorSet};

        let scalar = FieldDescriptorProto {
            name: Some("body".to_owned()),
            number: Some(1),
            label: Some(Label::Optional.into()),
            r#type: Some(Type::String.into()),
            ..Default::default()
        };
        let nested = FieldDescriptorProto {
            name: Some("nested".to_owned()),
            number: Some(2),
            label: Some(Label::Optional.into()),
            r#type: Some(Type::Message.into()),
            type_name: Some(".Inner".to_owned()),
            ..Default::default()
        };
        let pool = prost_reflect::DescriptorPool::from_file_descriptor_set(FileDescriptorSet {
            file: vec![FileDescriptorProto {
                name: Some("nested.proto".to_owned()),
                message_type: vec![
                    DescriptorProto {
                        name: Some("Input".to_owned()),
                        field: vec![scalar.clone(), nested],
                        ..Default::default()
                    },
                    DescriptorProto {
                        name: Some("Inner".to_owned()),
                        field: vec![scalar],
                        ..Default::default()
                    },
                ],
                ..Default::default()
            }],
        })
        .unwrap();
        let input = pool.get_message_by_name("Input").unwrap();
        let route = Route::new(
            "Fetch".to_owned(),
            routerama::HttpMethod::POST,
            "/".to_owned(),
            RequestBody::Field("body".to_owned()),
            ResponseBody::Whole,
        );
        let parameters = serde_json::to_value(Builder::default().parameters(&route, &input)).unwrap();
        assert_eq!(
            parameters,
            serde_json::json!([{
                "name": "nested.body",
                "in": "query",
                "required": false,
                "schema": {"type": "string"}
            }])
        );
    }

    #[test]
    fn unresolved_parameter_paths_use_string_schema_without_panicking() {
        use prost_types::{DescriptorProto, FileDescriptorProto, FileDescriptorSet};

        let pool = prost_reflect::DescriptorPool::from_file_descriptor_set(FileDescriptorSet {
            file: vec![FileDescriptorProto {
                name: Some("empty.proto".to_owned()),
                message_type: vec![DescriptorProto {
                    name: Some("Empty".to_owned()),
                    ..Default::default()
                }],
                ..Default::default()
            }],
        })
        .unwrap();
        let input = pool.get_message_by_name("Empty").unwrap();
        let mut builder = Builder::default();
        assert!(builder.resolve_field(&input, &[]).is_none());
        assert!(builder.resolve_field(&input, &["missing".to_owned(), "leaf".to_owned()]).is_none());
        let route = Route::new(
            "Fetch".to_owned(),
            routerama::HttpMethod::GET,
            "/{missing.leaf}".to_owned(),
            RequestBody::Whole,
            ResponseBody::Whole,
        );
        let parameters = serde_json::to_value(builder.parameters(&route, &input)).unwrap();
        assert_eq!(
            parameters,
            serde_json::json!([{
                "name": "missing.leaf",
                "in": "path",
                "required": true,
                "schema": {"type": "string"}
            }])
        );
        assert!(builder.schemas.is_empty());
    }

    #[test]
    fn capture_representation_requires_at_most_one_single_segment() {
        for (pattern, representable) in [("/v1/{name=items/*}", true), ("/v1/{name=*/*}", false)] {
            let template = PathTemplate::parse(pattern, http_path_template::Grammar::default()).unwrap();
            let variable = template
                .segments()
                .iter()
                .find_map(|segment| match segment {
                    Segment::Variable(variable) => Some(variable),
                    _ => None,
                })
                .unwrap();
            assert_eq!(representable_capture(variable), representable, "{pattern}");
        }
    }

    fn compile(source: &str) -> Vec<u8> {
        compile_files(&[("test.proto", source)])
    }

    fn compile_files(files: &[(&str, &str)]) -> Vec<u8> {
        crate::build::compile_files(files, true)
    }

    fn info() -> OpenApiInfo {
        OpenApiInfo::new("Test", "v1")
    }

    /// The per-service OpenAPI documents for `bytes`, keyed by module name.
    fn specs_with(bytes: &[u8], options: &DescriptorOptions, info: &OpenApiInfo) -> Vec<(String, Value)> {
        let mut generator = Generator::builder().emit_openapi_spec(Some(info.clone())).build();
        generator.add_all(ServiceDefinition::from_fds(bytes, options).expect("decode"));
        generator
            .generate()
            .unwrap()
            .1
            .iter()
            .filter_map(|output| {
                output
                    .openapi_spec()
                    .map(|spec| (output.module_name().to_owned(), serde_json::from_str(spec).expect("valid json")))
            })
            .collect()
    }

    fn doc(source: &str) -> Value {
        doc_with(source, &DescriptorOptions::new(), &info())
    }

    fn doc_with(source: &str, options: &DescriptorOptions, info: &OpenApiInfo) -> Value {
        let mut specs = specs_with(&compile(source), options, info);
        assert_eq!(specs.len(), 1, "expected exactly one service document");
        specs.pop().expect("one doc").1
    }

    #[cfg_attr(
        miri,
        ignore = "in-process protox compilation exceeds the Miri budget; native and cargo careful retain this coverage"
    )]
    #[test]
    fn document_header_and_info() {
        let doc = doc(r#"
                syntax = "proto3";
                package test;
                import "google/api/annotations.proto";
                service S { rpc Get(Req) returns (Res) { option (google.api.http) = { get: "/v1/x" }; } }
                message Req {}
                message Res { string name = 1; }
            "#);
        assert_eq!(doc["openapi"], "3.1.0");
        assert_eq!(doc["info"]["title"], "Test");
        assert_eq!(doc["info"]["version"], "v1");
        assert!(doc.get("servers").is_none(), "empty servers are omitted");
    }

    #[cfg_attr(
        miri,
        ignore = "in-process protox compilation exceeds the Miri budget; native and cargo careful retain this coverage"
    )]
    #[test]
    fn servers_are_emitted_when_configured() {
        let info = OpenApiInfo::new("Test", "v1")
            .add_server("https://a.test")
            .add_server("https://b.test");
        assert_eq!(info.servers(), ["https://a.test".to_owned(), "https://b.test".to_owned()]);
        let doc = doc_with(
            r#"
                syntax = "proto3";
                package test;
                import "google/api/annotations.proto";
                service S { rpc Get(Req) returns (Res) { option (google.api.http) = { get: "/v1/x" }; } }
                message Req {}
                message Res {}
            "#,
            &DescriptorOptions::new(),
            &info,
        );
        assert_eq!(doc["servers"][0]["url"], "https://a.test");
        assert_eq!(doc["servers"][1]["url"], "https://b.test");
    }

    #[cfg_attr(
        miri,
        ignore = "in-process protox compilation exceeds the Miri budget; native and cargo careful retain this coverage"
    )]
    #[test]
    fn path_verb_and_operation_id() {
        let doc = doc(r#"
                syntax = "proto3";
                package test;
                import "google/api/annotations.proto";
                service S {
                  rpc CreateThing(Thing) returns (Thing) { option (google.api.http) = { post: "/v1/things" body: "*" }; }
                }
                message Thing { string name = 1; }
            "#);
        let op = &doc["paths"]["/v1/things"]["post"];
        assert_eq!(op["operationId"], "CreateThing");
        assert!(op.get("parameters").is_none(), "no path/query params");
    }

    #[cfg_attr(
        miri,
        ignore = "in-process protox compilation exceeds the Miri budget; native and cargo careful retain this coverage"
    )]
    #[test]
    fn root_paths_keep_their_leading_slash_with_and_without_a_verb() {
        let doc = doc(r#"
            syntax = "proto3";
            package test;
            import "google/api/annotations.proto";
            message R {}
            service S {
                rpc Root(R) returns (R) { option (google.api.http) = { get: "/" }; }
                rpc Ping(R) returns (R) { option (google.api.http) = { post: "/:ping" }; }
                rpc Other(R) returns (R) { option (google.api.http) = { get: "/other" }; }
            }
        "#);
        let paths = doc["paths"].as_object().unwrap();
        assert_eq!(paths.len(), 3);
        assert_eq!(paths["/"]["get"]["operationId"], "Root");
        assert_eq!(paths["/:ping"]["post"]["operationId"], "Ping");
        assert_eq!(paths["/other"]["get"]["operationId"], "Other");
    }

    #[cfg_attr(
        miri,
        ignore = "in-process protox compilation exceeds the Miri budget; native and cargo careful retain this coverage"
    )]
    #[test]
    fn additional_bindings_keep_declaration_order_even_when_sorted_before_the_primary() {
        let doc = doc(r#"
            syntax = "proto3";
            package test;
            import "google/api/annotations.proto";
            message R {}
            service S {
                rpc Lookup(R) returns (R) { option (google.api.http) = {
                    get: "/z"
                    additional_bindings { post: "/b" body: "*" }
                    additional_bindings { get: "/a" }
                }; }
            }
        "#);
        assert_eq!(doc["paths"]["/z"]["get"]["operationId"], "Lookup");
        assert_eq!(doc["paths"]["/b"]["post"]["operationId"], "Lookup.2");
        assert_eq!(doc["paths"]["/a"]["get"]["operationId"], "Lookup.3");
    }

    #[cfg_attr(
        miri,
        ignore = "in-process protox compilation exceeds the Miri budget; native and cargo careful retain this coverage"
    )]
    #[test]
    fn supported_custom_methods_are_operations_and_omissions_preserve_method_case() {
        let doc = doc(r#"
            syntax = "proto3";
            package test;
            import "google/api/annotations.proto";
            message R {}
            service S {
                rpc Probe(R) returns (R) { option (google.api.http) = { custom {kind: "HEAD" path: "/items"} }; }
                rpc Search(R) returns (R) { option (google.api.http) = {
                    custom {kind: "M-SEARCH" path: "/items"}
                    additional_bindings { custom {kind: "m-search" path: "/items"} }
                }; }
            }
        "#);
        let item = doc["paths"]["/items"].as_object().unwrap();
        assert_eq!(item.len(), 1);
        assert_eq!(item["head"]["operationId"], "Probe");
        let omissions = doc["x-rest-over-grpc-omitted-operations"].as_array().unwrap();
        assert_eq!(omissions.len(), 2);
        assert_eq!(omissions[0]["operationId"], "Search");
        assert_eq!(omissions[1]["operationId"], "Search.2");
        assert_eq!(omissions[0]["method"], "M-SEARCH");
        assert_eq!(omissions[1]["method"], "m-search");
        assert_eq!(omissions[0]["path"], "/items");
        assert!(omissions[0]["reason"].as_str().unwrap().contains("HTTP method"));
    }

    #[cfg_attr(
        miri,
        ignore = "in-process protox compilation exceeds the Miri budget; native and cargo careful retain this coverage"
    )]
    #[test]
    fn equivalent_paths_share_parameter_names_without_changing_query_names_or_schemas() {
        let doc = doc(r#"
            syntax = "proto3";
            package test;
            import "google/api/annotations.proto";
            message ById { string id = 1; }
            message ByName { int32 name = 1; string filter = 2; }
            service S {
                rpc Get(ById) returns (ById) { option (google.api.http) = { get: "/pets/{id}" }; }
                rpc Delete(ByName) returns (ById) { option (google.api.http) = { delete: "/pets/{name}" }; }
                rpc Watch(ByName) returns (ById) { option (google.api.http) = { get: "/pets/{name}:watch" }; }
                rpc Special(ByName) returns (ById) { option (google.api.http) = { get: "/pets/special" }; }
            }
        "#);
        let paths = doc["paths"].as_object().unwrap();
        assert_eq!(paths.len(), 3);
        assert_eq!(paths["/pets/{id}"]["get"]["parameters"][0]["name"], "id");
        let parameters = &paths["/pets/{id}"]["delete"]["parameters"];
        assert_eq!(parameters[0]["name"], "id");
        assert_eq!(parameters[0]["schema"]["type"], "integer");
        assert_eq!(parameters[1]["name"], "filter");
        assert_eq!(paths["/pets/{name}:watch"]["get"]["parameters"][0]["name"], "name");
        assert_eq!(paths["/pets/special"]["get"]["operationId"], "Special");
    }

    #[cfg_attr(
        miri,
        ignore = "in-process protox compilation exceeds the Miri budget; native and cargo careful retain this coverage"
    )]
    #[test]
    fn fixed_prefix_capture_is_represented_but_rest_capture_is_explicitly_omitted() {
        let bytes = compile(
            r#"
            syntax = "proto3";
            package test;
            import "google/api/annotations.proto";
            message Req { string name = 1; string path = 2; }
            service S {
                rpc Get(Req) returns (Req) {
                    option (google.api.http) = { get: "/v1/{name=items/*}" };
                }
                rpc GetTree(Req) returns (Req) {
                    option (google.api.http) = { get: "/v1/tree/{path=**}" };
                }
                rpc GetSuffix(Req) returns (Req) {
                    option (google.api.http) = { get: "/v1/suffix/{name=*/detail}" };
                }
                rpc GetLiteral(Req) returns (Req) {
                    option (google.api.http) = { get: "/v1/{name=items}" };
                }
            }
        "#,
        );
        let mut specs = specs_with(&bytes, &DescriptorOptions::new(), &info());
        let doc = specs.pop().unwrap().1;
        let paths = doc["paths"].as_object().unwrap();
        assert_eq!(paths["/v1/items/{name}"]["get"]["operationId"], "Get");
        let parameter = &paths["/v1/items/{name}"]["get"]["parameters"][0];
        assert_eq!(parameter["name"], "name");
        assert_eq!(parameter["x-rest-over-grpc-capture-prefix"], "items/");
        assert_eq!(
            paths["/v1/suffix/{name}/detail"]["get"]["parameters"][0]["x-rest-over-grpc-capture-suffix"],
            "/detail"
        );
        assert_eq!(paths["/v1/items"]["get"]["operationId"], "GetLiteral");
        let parameters = paths["/v1/items"]["get"]["parameters"].as_array().unwrap();
        assert!(parameters.iter().all(|parameter| parameter["name"] != "name"));
        assert!(
            !paths.contains_key("/v1/tree/{path}"),
            "multi-segment wildcard must not masquerade as one segment"
        );
        let omitted = &doc["x-rest-over-grpc-omitted-operations"][0];
        assert_eq!(omitted["path"], "/v1/tree/{path=**}");
        assert_eq!(omitted["method"], "get");
        assert_eq!(omitted["operationId"], "GetTree");
        assert!(omitted["reason"].as_str().unwrap().contains("multiple segments"));
    }

    #[cfg_attr(
        miri,
        ignore = "in-process protox compilation exceeds the Miri budget; native and cargo careful retain this coverage"
    )]
    #[test]
    fn multiple_methods_on_one_path_coexist_in_the_path_item() {
        let doc = doc(r#"
                syntax = "proto3";
                package test;
                import "google/api/annotations.proto";
                service S {
                  rpc Get(Req) returns (Res) { option (google.api.http) = { get: "/v1/things/{id}" }; }
                  rpc Delete(Req) returns (Res) { option (google.api.http) = { delete: "/v1/things/{id}" }; }
                }
                message Req { string id = 1; }
                message Res {}
            "#);
        let item = &doc["paths"]["/v1/things/{id}"];
        assert_eq!(item["get"]["operationId"], "Get");
        assert_eq!(item["delete"]["operationId"], "Delete");
    }

    #[cfg_attr(
        miri,
        ignore = "in-process protox compilation exceeds the Miri budget; native and cargo careful retain this coverage"
    )]
    #[test]
    fn path_parameters_resolve_field_types() {
        let doc = doc(r#"
                syntax = "proto3";
                package test;
                import "google/api/annotations.proto";
                service S {
                  rpc Shelf(ShelfReq) returns (Resp) { option (google.api.http) = { get: "/v1/shelves/{shelf}" }; }
                  rpc Nested(NestedReq) returns (Resp) { option (google.api.http) = { get: "/v1/{params.org}/{params.count}" }; }
                }
                message Resp {}
                message ShelfReq { string shelf = 1; }
                message NestedReq { Params params = 1; }
                message Params { string org = 1; int32 count = 2; }
            "#);

        let params = doc["paths"]["/v1/shelves/{shelf}"]["get"]["parameters"].as_array().expect("params");
        assert_eq!(params.len(), 1);
        assert_eq!(params[0]["name"], "shelf");
        assert_eq!(params[0]["in"], "path");
        assert_eq!(params[0]["required"], true);
        assert_eq!(params[0]["schema"]["type"], "string");

        let params = doc["paths"]["/v1/{params.org}/{params.count}"]["get"]["parameters"]
            .as_array()
            .expect("params");
        let org = params.iter().find(|p| p["name"] == "params.org").expect("org param");
        assert_eq!(org["schema"]["type"], "string");
        let count = params.iter().find(|p| p["name"] == "params.count").expect("count param");
        assert_eq!(count["schema"]["type"], "integer");
        assert_eq!(count["schema"]["format"], "int32");
    }

    #[cfg_attr(
        miri,
        ignore = "in-process protox compilation exceeds the Miri budget; native and cargo careful retain this coverage"
    )]
    #[test]
    fn resolve_field_returns_none_for_missing_and_scalar_intermediate_segments() {
        // Scalar-intermediate paths are rejected upstream by path-field
        // validation, so the defensive `None` arms are exercised directly.
        let bytes = compile(
            r#"
                syntax = "proto3";
                package test;
                message Inner { string leaf = 1; }
                message Req { string scalar = 1; Inner inner = 2; }
            "#,
        );
        let pool = prost_reflect::DescriptorPool::decode(bytes.as_slice()).expect("pool decodes");
        let message = pool.get_message_by_name("test.Req").expect("Req exists");
        let mut builder = Builder::default();

        // A non-leaf segment names a scalar, so the walk cannot descend.
        assert!(builder.resolve_field(&message, &["scalar".to_owned(), "leaf".to_owned()]).is_none());
        // A missing segment yields `None`.
        assert!(builder.resolve_field(&message, &["absent".to_owned()]).is_none());
        // A valid nested path resolves to the leaf schema.
        assert!(builder.resolve_field(&message, &["inner".to_owned(), "leaf".to_owned()]).is_some());
    }

    #[cfg_attr(
        miri,
        ignore = "in-process protox compilation exceeds the Miri budget; native and cargo careful retain this coverage"
    )]
    #[test]
    fn query_parameters_use_json_names_and_nesting() {
        let doc = doc(r#"
                syntax = "proto3";
                package test;
                import "google/api/annotations.proto";
                service S { rpc List(Req) returns (Res) { option (google.api.http) = { get: "/v1/items" }; } }
                message Req { string free_text = 1; Page page = 2; }
                message Page { int32 page_size = 1; }
                message Res {}
            "#);
        let params = doc["paths"]["/v1/items"]["get"]["parameters"].as_array().expect("params");
        let text = params.iter().find(|p| p["name"] == "freeText").expect("freeText query");
        assert_eq!(text["in"], "query");
        assert_eq!(text["required"], false);
        assert_eq!(text["schema"]["type"], "string");
        let size = params.iter().find(|p| p["name"] == "page.pageSize").expect("nested query");
        assert_eq!(size["schema"]["type"], "integer");
    }

    #[cfg_attr(
        miri,
        ignore = "in-process protox compilation exceeds the Miri budget; native and cargo careful retain this coverage"
    )]
    #[test]
    fn query_excludes_path_and_body_fields() {
        let doc = doc(r#"
                syntax = "proto3";
                package test;
                import "google/api/annotations.proto";
                service S { rpc Update(Req) returns (Res) {
                  option (google.api.http) = { patch: "/v1/things/{id}" body: "request_payload" };
                } }
                message Req { string id = 1; Payload request_payload = 2; string extra = 3; }
                message Payload { string data = 1; }
                message Res {}
            "#);
        let op = &doc["paths"]["/v1/things/{id}"]["patch"];
        let params = op["parameters"].as_array().expect("params");
        let names: Vec<&str> = params.iter().map(|p| p["name"].as_str().unwrap()).collect();
        assert!(names.contains(&"id"), "path param present");
        assert!(names.contains(&"extra"), "unbound field is a query param");
        assert!(!names.contains(&"requestPayload"), "body field is not a query param");
        assert_eq!(
            op["requestBody"]["content"]["application/json"]["schema"]["$ref"],
            "#/components/schemas/test.Payload"
        );
    }

    #[cfg_attr(
        miri,
        ignore = "in-process protox compilation exceeds the Miri budget; native and cargo careful retain this coverage"
    )]
    #[test]
    fn whole_body_binds_request_message_and_leaves_no_query() {
        let doc = doc(r#"
                syntax = "proto3";
                package test;
                import "google/api/annotations.proto";
                service S { rpc Create(Req) returns (Res) {
                  option (google.api.http) = { post: "/v1/things" body: "*" };
                } }
                message Req { string name = 1; string other = 2; }
                message Res {}
            "#);
        let op = &doc["paths"]["/v1/things"]["post"];
        assert!(op.get("parameters").is_none(), "whole body leaves no query params");
        assert_eq!(op["requestBody"]["required"], true);
        assert_eq!(
            op["requestBody"]["content"]["application/json"]["schema"]["$ref"],
            "#/components/schemas/test.Req"
        );
    }

    #[cfg_attr(
        miri,
        ignore = "in-process protox compilation exceeds the Miri budget; native and cargo careful retain this coverage"
    )]
    #[test]
    fn unknown_body_field_is_rejected() {
        let error = ServiceDefinition::from_fds(
            compile(
                r#"
                syntax = "proto3";
                package test;
                import "google/api/annotations.proto";
                service S { rpc Create(Req) returns (Res) {
                  option (google.api.http) = { post: "/v1/things" body: "nonexistent" };
                } }
                message Req { string name = 1; }
                message Res {}
            "#,
            ),
            &DescriptorOptions::new(),
        )
        .expect_err("unknown body field is rejected");
        assert!(error.is_unknown_field());
        assert!(!error.to_string().is_empty());
    }

    #[cfg_attr(
        miri,
        ignore = "in-process protox compilation exceeds the Miri budget; native and cargo careful retain this coverage"
    )]
    #[test]
    fn get_has_no_request_body() {
        let doc = doc(r#"
                syntax = "proto3";
                package test;
                import "google/api/annotations.proto";
                service S { rpc Get(Req) returns (Res) { option (google.api.http) = { get: "/v1/x" }; } }
                message Req {}
                message Res {}
            "#);
        assert!(doc["paths"]["/v1/x"]["get"].get("requestBody").is_none());
    }

    #[cfg_attr(
        miri,
        ignore = "in-process protox compilation exceeds the Miri budget; native and cargo careful retain this coverage"
    )]
    #[test]
    fn response_body_whole_and_field() {
        let doc = doc(r#"
                syntax = "proto3";
                package test;
                import "google/api/annotations.proto";
                service S {
                  rpc Whole(Req) returns (Res) { option (google.api.http) = { get: "/v1/whole" }; }
                  rpc Sub(Req) returns (Res) { option (google.api.http) = { get: "/v1/sub" response_body: "thing" }; }
                }
                message Req {}
                message Res { Thing thing = 1; }
                message Thing { string name = 1; }
            "#);
        let whole = &doc["paths"]["/v1/whole"]["get"]["responses"]["200"]["content"]["application/json"]["schema"];
        assert_eq!(whole["$ref"], "#/components/schemas/test.Res");
        let sub = &doc["paths"]["/v1/sub"]["get"]["responses"]["200"]["content"]["application/json"]["schema"];
        assert_eq!(
            sub,
            &serde_json::json!({"anyOf": [{"$ref": "#/components/schemas/test.Thing"}, {"type": "null"}]})
        );
        assert_eq!(doc["components"]["schemas"]["test.Thing"]["type"], "object");
        assert_eq!(
            doc["components"]["schemas"]["test.Res"]["properties"]["thing"]["$ref"],
            "#/components/schemas/test.Thing"
        );
    }

    #[cfg_attr(
        miri,
        ignore = "in-process protox compilation exceeds the Miri budget; native and cargo careful retain this coverage"
    )]
    #[test]
    fn projected_responses_allow_null_only_for_fields_with_presence() {
        let doc = doc(r#"
            syntax = "proto3";
            package test;
            import "google/api/annotations.proto";
            message R {}
            message Reply {
                R item = 1; optional int32 count = 2; int32 total = 3;
                optional string display_name = 4 [json_name = "title"];
                int32 title = 5 [json_name = "heading"];
            }
            service S {
                rpc Read(R) returns (Reply) { option (google.api.http) = {
                    get: "/item" response_body: "item"
                    additional_bindings { get: "/count" response_body: "count" }
                    additional_bindings { get: "/total" response_body: "total" }
                    additional_bindings { get: "/title" response_body: "display_name" }
                }; }
                rpc Watch(R) returns (stream Reply) { option (google.api.http) = {
                    get: "/item:watch" response_body: "item"
                    additional_bindings { get: "/count:watch" response_body: "count" }
                    additional_bindings { get: "/total:watch" response_body: "total" }
                    additional_bindings { get: "/title:watch" response_body: "display_name" }
                }; }
            }
        "#);
        let integer = serde_json::json!({"type":"integer","format":"int32"});
        for (path, schema) in [
            (
                "/item",
                serde_json::json!({"anyOf":[{"$ref":"#/components/schemas/test.R"},{"type":"null"}]}),
            ),
            ("/count", serde_json::json!({"anyOf":[integer,{"type":"null"}]})),
            ("/total", integer),
            ("/title", serde_json::json!({"anyOf":[{"type":"string"},{"type":"null"}]})),
        ] {
            let unary = &doc["paths"][path]["get"]["responses"]["200"]["content"]["application/json"]["schema"];
            let stream = &doc["paths"][format!("{path}:watch")]["get"]["responses"]["200"]["content"]["application/json"]["schema"];
            assert_eq!(unary, &schema, "{path}");
            assert_eq!(stream, &serde_json::json!({"type":"array", "items":schema}), "{path}");
        }
    }

    #[cfg_attr(
        miri,
        ignore = "in-process protox compilation exceeds the Miri budget; native and cargo careful retain this coverage"
    )]
    #[test]
    fn whole_float_wrappers_allow_numbers_and_only_the_three_protojson_special_strings() {
        let doc = doc(r#"
            syntax = "proto3";
            import "google/api/annotations.proto";
            import "google/protobuf/wrappers.proto";
            message Request {}
            service S {
                rpc Single(Request) returns (google.protobuf.FloatValue) { option (google.api.http) = { get: "/single" }; }
                rpc Double(Request) returns (google.protobuf.DoubleValue) { option (google.api.http) = { get: "/double" }; }
            }
        "#);
        for (path, format) in [("/single", "float"), ("/double", "double")] {
            assert_eq!(
                doc["paths"][path]["get"]["responses"]["200"]["content"]["application/json"]["schema"],
                serde_json::json!({"anyOf":[{"type":"number","format":format},{"type":"string","enum":["NaN","Infinity","-Infinity"]}]})
            );
        }
    }

    #[cfg_attr(
        miri,
        ignore = "in-process protox compilation exceeds the Miri budget; native and cargo careful retain this coverage"
    )]
    #[test]
    fn whole_well_known_messages_use_the_same_json_shape_as_fields() {
        let doc = doc(r#"
            syntax = "proto3";
            package test;
            import "google/api/annotations.proto";
            import "google/protobuf/timestamp.proto";
            message Envelope { google.protobuf.Timestamp at = 1; }
            service S {
                rpc Echo(google.protobuf.Timestamp) returns (google.protobuf.Timestamp) {
                    option (google.api.http) = { post: "/echo" body: "*" };
                }
                rpc Watch(Envelope) returns (stream google.protobuf.Timestamp) {
                    option (google.api.http) = { post: "/watch" body: "*" };
                }
            }
        "#);
        let timestamp = &doc["components"]["schemas"]["test.Envelope"]["properties"]["at"];
        assert_eq!(timestamp, &serde_json::json!({"type":"string","format":"date-time"}));
        let echo = &doc["paths"]["/echo"]["post"];
        assert_eq!(&echo["requestBody"]["content"]["application/json"]["schema"], timestamp);
        assert_eq!(&echo["responses"]["200"]["content"]["application/json"]["schema"], timestamp);
        let watch = &doc["paths"]["/watch"]["post"];
        assert_eq!(
            watch["requestBody"]["content"]["application/json"]["schema"]["$ref"],
            "#/components/schemas/test.Envelope"
        );
        assert_eq!(
            &watch["responses"]["200"]["content"]["application/json"]["schema"]["items"],
            timestamp
        );
    }

    #[cfg_attr(
        miri,
        ignore = "in-process protox compilation exceeds the Miri budget; native and cargo careful retain this coverage"
    )]
    #[test]
    fn unknown_response_body_field_is_rejected() {
        let error = ServiceDefinition::from_fds(
            compile(
                r#"
                syntax = "proto3";
                package test;
                import "google/api/annotations.proto";
                service S {
                  rpc Missing(Req) returns (Res) { option (google.api.http) = { get: "/v1/missing" response_body: "nope" }; }
                }
                message Req {}
                message Res { Thing thing = 1; }
                message Thing { string name = 1; }
            "#,
            ),
            &DescriptorOptions::new(),
        )
        .expect_err("unknown response_body field is rejected");
        assert!(error.is_unknown_field());
        assert!(!error.to_string().is_empty());
    }

    #[cfg_attr(
        miri,
        ignore = "in-process protox compilation exceeds the Miri budget; native and cargo careful retain this coverage"
    )]
    #[test]
    fn server_streaming_response_is_an_array() {
        let doc = doc(r#"
                syntax = "proto3";
                package test;
                import "google/api/annotations.proto";
                service S { rpc Stream(Req) returns (stream Thing) { option (google.api.http) = { get: "/v1/things:watch" }; } }
                message Req {}
                message Thing { string name = 1; }
            "#);
        let response = &doc["paths"]["/v1/things:watch"]["get"]["responses"]["200"];
        let schema = &response["content"]["application/json"]["schema"];
        assert_eq!(schema["type"], "array");
        assert_eq!(schema["items"]["$ref"], "#/components/schemas/test.Thing");
        assert!(response["description"].as_str().unwrap().contains("NDJSON"));
    }

    #[cfg_attr(
        miri,
        ignore = "in-process protox compilation exceeds the Miri budget; native and cargo careful retain this coverage"
    )]
    #[test]
    fn error_response_references_status_schema() {
        let doc = doc(r#"
                syntax = "proto3";
                package test;
                import "google/api/annotations.proto";
                service S { rpc Get(Req) returns (Res) { option (google.api.http) = { get: "/v1/x" }; } }
                message Req {}
                message Res {}
            "#);
        let default = &doc["paths"]["/v1/x"]["get"]["responses"]["default"];
        assert_eq!(
            default["content"]["application/json"]["schema"]["$ref"],
            "#/components/schemas/google.rpc.Status"
        );
        let status = &doc["components"]["schemas"]["google.rpc.Status"];
        assert_eq!(status["type"], "object");
        assert_eq!(status["properties"]["code"]["type"], "integer");
        assert_eq!(status["properties"]["code"]["format"], "int32");
        assert_eq!(status["properties"]["message"]["type"], "string");
        assert_eq!(status["properties"]["details"]["type"], "array");
        assert_eq!(status["properties"]["details"]["items"], serde_json::json!({}));
    }

    #[cfg_attr(
        miri,
        ignore = "in-process protox compilation exceeds the Miri budget; native and cargo careful retain this coverage"
    )]
    #[test]
    fn user_message_named_status_does_not_collide_with_the_error_schema() {
        let doc = doc(r#"
                syntax = "proto3";
                package test;
                import "google/api/annotations.proto";
                service S { rpc Get(Req) returns (Status) { option (google.api.http) = { get: "/v1/x" }; } }
                message Req {}
                message Status { string state = 1; }
            "#);
        // The user's `test.Status` and the error `google.rpc.Status` are distinct schemas.
        let ok = &doc["paths"]["/v1/x"]["get"]["responses"]["200"]["content"]["application/json"]["schema"];
        assert_eq!(ok["$ref"], "#/components/schemas/test.Status");
        let user_status = &doc["components"]["schemas"]["test.Status"];
        assert_eq!(user_status["properties"]["state"]["type"], "string");
        let error_status = &doc["components"]["schemas"]["google.rpc.Status"];
        assert_eq!(error_status["properties"]["code"]["format"], "int32");
    }

    #[cfg_attr(
        miri,
        ignore = "in-process protox compilation exceeds the Miri budget; native and cargo careful retain this coverage"
    )]
    #[test]
    #[expect(clippy::too_many_lines, reason = "consolidates schema cases to avoid repeated proto compilations")]
    fn message_field_schemas_cover_scalars_enums_collections_recursion_and_well_known_types() {
        let doc = doc(r#"
                syntax = "proto3";
                package test;
                import "google/api/annotations.proto";
                import "google/protobuf/timestamp.proto";
                import "google/protobuf/duration.proto";
                import "google/protobuf/field_mask.proto";
                import "google/protobuf/wrappers.proto";
                import "google/protobuf/struct.proto";
                import "google/protobuf/empty.proto";
                import "google/protobuf/any.proto";
                service S {
                  rpc GetTypes(Req) returns (Types) { option (google.api.http) = { get: "/v1/types" }; }
                  rpc GetPalette(Req) returns (Palette) { option (google.api.http) = { get: "/v1/palette" }; }
                  rpc GetNode(Req) returns (Node) { option (google.api.http) = { get: "/v1/node" }; }
                  rpc GetWkt(Req) returns (W) { option (google.api.http) = { get: "/v1/wkt" }; }
                }
                message Req {}
                message Types {
                  double a_double = 1; float a_float = 2;
                  int32 a_i32 = 3; sint32 a_si32 = 4; sfixed32 a_sf32 = 5;
                  uint32 a_u32 = 6; fixed32 a_f32 = 7;
                  int64 a_i64 = 8; sint64 a_si64 = 9; sfixed64 a_sf64 = 10;
                  uint64 a_u64 = 11; fixed64 a_f64 = 12;
                  bool a_bool = 13; string a_string = 14; bytes a_bytes = 15;
                }
                enum Color { RED = 0; GREEN = 1; }
                message Palette {
                  Color color = 1;
                  Color accent = 2;
                  repeated string tags = 3;
                  map<string, int32> counts = 4;
                }
                message Node { string id = 1; Node parent = 2; repeated Node children = 3; }
                message W {
                  google.protobuf.Timestamp ts = 1;
                  google.protobuf.Duration dur = 2;
                  google.protobuf.FieldMask mask = 3;
                  google.protobuf.DoubleValue dv = 4;
                  google.protobuf.FloatValue fv = 5;
                  google.protobuf.Int32Value i32v = 6;
                  google.protobuf.UInt32Value u32v = 7;
                  google.protobuf.Int64Value i64v = 8;
                  google.protobuf.UInt64Value u64v = 9;
                  google.protobuf.BoolValue bv = 10;
                  google.protobuf.StringValue sv = 11;
                  google.protobuf.BytesValue bytesv = 12;
                  google.protobuf.Struct st = 13;
                  google.protobuf.Value val = 14;
                  google.protobuf.ListValue lst = 15;
                  google.protobuf.Empty empty = 16;
                  google.protobuf.Any any = 17;
                }
            "#);

        let props = &doc["components"]["schemas"]["test.Types"]["properties"];
        assert_eq!(props["aDouble"], serde_json::json!({"type":"number","format":"double"}));
        assert_eq!(props["aFloat"], serde_json::json!({"type":"number","format":"float"}));
        assert_eq!(props["aI32"], serde_json::json!({"type":"integer","format":"int32"}));
        assert_eq!(props["aSi32"], serde_json::json!({"type":"integer","format":"int32"}));
        assert_eq!(props["aSf32"], serde_json::json!({"type":"integer","format":"int32"}));
        assert_eq!(props["aU32"], serde_json::json!({"type":"integer","format":"uint32"}));
        assert_eq!(props["aF32"], serde_json::json!({"type":"integer","format":"uint32"}));
        assert_eq!(props["aI64"], serde_json::json!({"type":"string","format":"int64"}));
        assert_eq!(props["aSi64"], serde_json::json!({"type":"string","format":"int64"}));
        assert_eq!(props["aSf64"], serde_json::json!({"type":"string","format":"int64"}));
        assert_eq!(props["aU64"], serde_json::json!({"type":"string","format":"uint64"}));
        assert_eq!(props["aF64"], serde_json::json!({"type":"string","format":"uint64"}));
        assert_eq!(props["aBool"], serde_json::json!({"type":"boolean"}));
        assert_eq!(props["aString"], serde_json::json!({"type":"string"}));
        assert_eq!(props["aBytes"], serde_json::json!({"type":"string","format":"byte"}));

        let props = &doc["components"]["schemas"]["test.Palette"]["properties"];
        assert_eq!(props["color"]["$ref"], "#/components/schemas/test.Color");
        assert_eq!(props["accent"]["$ref"], "#/components/schemas/test.Color");
        assert_eq!(props["tags"], serde_json::json!({"type":"array","items":{"type":"string"}}));
        assert_eq!(
            props["counts"],
            serde_json::json!({"type":"object","additionalProperties":{"type":"integer","format":"int32"}})
        );
        let color = &doc["components"]["schemas"]["test.Color"];
        assert_eq!(color["type"], "string");
        assert_eq!(color["enum"], serde_json::json!(["RED", "GREEN"]));

        let node = &doc["components"]["schemas"]["test.Node"];
        assert_eq!(node["properties"]["id"]["type"], "string");
        assert_eq!(node["properties"]["parent"]["$ref"], "#/components/schemas/test.Node");
        assert_eq!(node["properties"]["children"]["items"]["$ref"], "#/components/schemas/test.Node");

        let props = &doc["components"]["schemas"]["test.W"]["properties"];
        assert_eq!(props["ts"], serde_json::json!({"type":"string","format":"date-time"}));
        assert_eq!(props["dur"], serde_json::json!({"type":"string"}));
        assert_eq!(props["mask"], serde_json::json!({"type":"string"}));
        for (field, format) in [("dv", "double"), ("fv", "float")] {
            assert_eq!(
                props[field],
                serde_json::json!({"anyOf":[{"type":"number","format":format},{"type":"string","enum":["NaN","Infinity","-Infinity"]}]})
            );
        }
        assert_eq!(props["i32v"], serde_json::json!({"type":"integer","format":"int32"}));
        assert_eq!(props["u32v"], serde_json::json!({"type":"integer","format":"uint32"}));
        assert_eq!(props["i64v"], serde_json::json!({"type":"string","format":"int64"}));
        assert_eq!(props["u64v"], serde_json::json!({"type":"string","format":"uint64"}));
        assert_eq!(props["bv"], serde_json::json!({"type":"boolean"}));
        assert_eq!(props["sv"], serde_json::json!({"type":"string"}));
        assert_eq!(props["bytesv"], serde_json::json!({"type":"string","format":"byte"}));
        assert_eq!(props["st"], serde_json::json!({"type":"object"}));
        assert_eq!(props["val"], serde_json::json!({}));
        assert_eq!(props["lst"], serde_json::json!({"type":"array","items":{}}));
        assert_eq!(props["empty"], serde_json::json!({"type":"object"}));
        assert_eq!(props["any"], serde_json::json!({"type":"object"}));
    }

    #[cfg_attr(
        miri,
        ignore = "in-process protox compilation exceeds the Miri budget; native and cargo careful retain this coverage"
    )]
    #[test]
    fn well_known_type_as_query_parameter_is_inline() {
        let doc = doc(r#"
                syntax = "proto3";
                package test;
                import "google/api/annotations.proto";
                import "google/protobuf/timestamp.proto";
                service S { rpc List(Req) returns (Res) { option (google.api.http) = { get: "/v1/x" }; } }
                message Req { google.protobuf.Timestamp since = 1; }
                message Res {}
            "#);
        let params = doc["paths"]["/v1/x"]["get"]["parameters"].as_array().expect("params");
        let since = params.iter().find(|p| p["name"] == "since").expect("since query");
        assert_eq!(since["schema"], serde_json::json!({"type":"string","format":"date-time"}));
    }

    #[cfg_attr(
        miri,
        ignore = "in-process protox compilation exceeds the Miri budget; native and cargo careful retain this coverage"
    )]
    #[test]
    fn repeated_message_and_map_are_not_query_parameters() {
        let doc = doc(r#"
                syntax = "proto3";
                package test;
                import "google/api/annotations.proto";
                service S { rpc List(Req) returns (Res) { option (google.api.http) = { get: "/v1/x" }; } }
                message Req { repeated Nested items = 1; map<string, string> labels = 2; string keep = 3; }
                message Nested { string a = 1; }
                message Res {}
            "#);
        let op = &doc["paths"]["/v1/x"]["get"];
        let params = op["parameters"].as_array().expect("params");
        let names: Vec<&str> = params.iter().map(|p| p["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["keep"], "only the scalar leaf is a query param");
    }

    #[cfg_attr(
        miri,
        ignore = "in-process protox compilation exceeds the Miri budget; native and cargo careful retain this coverage"
    )]
    #[test]
    fn repeated_scalar_is_an_array_query_parameter() {
        let doc = doc(r#"
                syntax = "proto3";
                package test;
                import "google/api/annotations.proto";
                service S { rpc List(Req) returns (Res) { option (google.api.http) = { get: "/v1/x" }; } }
                message Req { repeated string tags = 1; }
                message Res {}
            "#);
        let params = doc["paths"]["/v1/x"]["get"]["parameters"].as_array().expect("params");
        let tags = params.iter().find(|p| p["name"] == "tags").expect("tags query");
        assert_eq!(tags["schema"], serde_json::json!({"type":"array","items":{"type":"string"}}));
    }

    #[cfg_attr(
        miri,
        ignore = "in-process protox compilation exceeds the Miri budget; native and cargo careful retain this coverage"
    )]
    #[test]
    fn path_explicitly_omits_wildcards_but_renders_verbs() {
        let doc = doc(r#"
                syntax = "proto3";
                package test;
                import "google/api/annotations.proto";
                service S {
                  rpc Single(Req) returns (Res) { option (google.api.http) = { get: "/v1/*/books" }; }
                  rpc Rest(Req) returns (Res) { option (google.api.http) = { get: "/v1/files/**" }; }
                  rpc Verb(Req) returns (Res) { option (google.api.http) = { get: "/v1/things:refresh" }; }
                }
                message Req {}
                message Res {}
            "#);
        let paths = doc["paths"].as_object().expect("paths");
        assert!(!paths.contains_key("/v1/*/books"), "unnamed wildcard cannot be represented");
        assert!(!paths.contains_key("/v1/files/**"), "rest wildcard cannot be represented");
        assert!(paths.contains_key("/v1/things:refresh"), "custom verb");
        let omissions = doc["x-rest-over-grpc-omitted-operations"].as_array().unwrap();
        assert_eq!(omissions.len(), 2);
        assert!(
            omissions
                .iter()
                .any(|op| op["path"] == "/v1/*/books" && op["operationId"] == "Single")
        );
        assert!(
            omissions
                .iter()
                .any(|op| op["path"] == "/v1/files/**" && op["operationId"] == "Rest")
        );
    }

    #[cfg_attr(
        miri,
        ignore = "in-process protox compilation exceeds the Miri budget; native and cargo careful retain this coverage"
    )]
    #[test]
    fn client_streaming_is_rejected() {
        let err = ServiceDefinition::from_fds(
            compile(
                r#"
                    syntax = "proto3";
                    package test;
                    import "google/api/annotations.proto";
                    service S { rpc Up(stream Req) returns (Res) { option (google.api.http) = { post: "/v1/up" body: "*" }; } }
                    message Req {}
                    message Res {}
                "#,
            ),
            &DescriptorOptions::new(),
        )
        .expect_err("client streaming is rejected");
        assert!(err.is_streaming());
        assert!(!err.to_string().is_empty());
    }

    #[cfg_attr(
        miri,
        ignore = "in-process protox compilation exceeds the Miri budget; native and cargo careful retain this coverage"
    )]
    #[test]
    fn methods_without_http_rule_are_skipped() {
        let doc = doc(r#"
                syntax = "proto3";
                package test;
                import "google/api/annotations.proto";
                service S {
                  rpc Plain(Req) returns (Res);
                  rpc Annotated(Req) returns (Res) { option (google.api.http) = { get: "/v1/x" }; }
                }
                message Req {}
                message Res {}
            "#);
        let paths = doc["paths"].as_object().expect("paths");
        assert_eq!(paths.len(), 1);
        assert!(paths.contains_key("/v1/x"));
    }

    #[cfg_attr(
        miri,
        ignore = "in-process protox compilation exceeds the Miri budget; native and cargo careful retain this coverage"
    )]
    #[test]
    fn recursive_request_query_params_terminate() {
        let doc = doc(r#"
                syntax = "proto3";
                package test;
                import "google/api/annotations.proto";
                service S { rpc Get(Node) returns (Res) { option (google.api.http) = { get: "/v1/nodes" }; } }
                message Node { string id = 1; Node parent = 2; string label = 3; }
                message Res {}
            "#);
        let params = doc["paths"]["/v1/nodes"]["get"]["parameters"].as_array().expect("query parameters");
        let names: Vec<&str> = params.iter().filter_map(|p| p["name"].as_str()).collect();
        assert!(names.contains(&"id"), "{names:?}");
        assert!(names.contains(&"label"), "{names:?}");
        assert!(!names.iter().any(|n| n.starts_with("parent")), "{names:?}");
    }

    #[cfg_attr(
        miri,
        ignore = "in-process protox compilation exceeds the Miri budget; native and cargo careful retain this coverage"
    )]
    #[test]
    fn mutually_recursive_request_query_params_terminate() {
        let doc = doc(r#"
                syntax = "proto3";
                package test;
                import "google/api/annotations.proto";
                service S { rpc Get(A) returns (Res) { option (google.api.http) = { get: "/v1/a" }; } }
                message A { string a_id = 1; B b = 2; }
                message B { string b_id = 1; A a = 2; }
                message Res {}
            "#);
        let params = doc["paths"]["/v1/a"]["get"]["parameters"].as_array().expect("query parameters");
        let names: Vec<&str> = params.iter().filter_map(|p| p["name"].as_str()).collect();
        assert!(names.contains(&"aId"), "{names:?}");
        assert!(names.contains(&"b.bId"), "{names:?}");
        assert!(!names.iter().any(|n| n.starts_with("b.a")), "{names:?}");
    }

    #[cfg_attr(
        miri,
        ignore = "in-process protox compilation exceeds the Miri budget; native and cargo careful retain this coverage"
    )]
    #[test]
    fn one_document_per_package_and_filtering() {
        let one = (
            "one.proto",
            r#"
                syntax = "proto3";
                package one;
                import "google/api/annotations.proto";
                service A { rpc Get(R) returns (R) { option (google.api.http) = { get: "/one" }; } }
                message R {}
            "#,
        );
        let two = (
            "two.proto",
            r#"
                syntax = "proto3";
                package two;
                import "google/api/annotations.proto";
                service B { rpc Get(R) returns (R) { option (google.api.http) = { get: "/two" }; } }
                message R {}
            "#,
        );

        let docs = specs_with(&compile_files(&[one, two]), &DescriptorOptions::new(), &info());
        assert_eq!(
            docs.iter().map(|(m, _)| m.clone()).collect::<Vec<_>>(),
            ["one".to_owned(), "two".to_owned()]
        );

        let filtered = specs_with(&compile_files(&[one, two]), &DescriptorOptions::new().package(".one"), &info());
        assert_eq!(filtered.iter().map(|(m, _)| m.clone()).collect::<Vec<_>>(), ["one".to_owned()]);
    }

    #[cfg_attr(
        miri,
        ignore = "in-process protox compilation exceeds the Miri budget; native and cargo careful retain this coverage"
    )]
    #[test]
    fn two_services_in_one_package_produce_a_spec_each() {
        let docs = specs_with(
            &compile(
                r#"
                    syntax = "proto3";
                    package test;
                    import "google/api/annotations.proto";
                    service A { rpc GetA(R) returns (R) { option (google.api.http) = { get: "/a" }; } }
                    service B { rpc GetB(R) returns (R) { option (google.api.http) = { get: "/b" }; } }
                    message R {}
                "#,
            ),
            &DescriptorOptions::new(),
            &info(),
        );
        assert_eq!(docs.len(), 2);
        assert!(docs.iter().all(|(module, _)| module == "test"));
        let has_path = |path: &str| {
            docs.iter()
                .any(|(_, doc)| doc["paths"].as_object().is_some_and(|paths| paths.contains_key(path)))
        };
        assert!(has_path("/a") && has_path("/b"));
    }

    #[test]
    fn invalid_descriptor_is_an_error() {
        let err = ServiceDefinition::from_fds(b"not a descriptor set", &DescriptorOptions::new()).expect_err("decode fails");
        assert!(!err.to_string().is_empty());
    }

    #[test]
    fn info_accessors() {
        let info = OpenApiInfo::new("T", "v9");
        assert_eq!(info.title(), "T");
        assert_eq!(info.version(), "v9");
        assert!(info.servers().is_empty());
    }
}
