// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Reading `google.api.http` annotations from a compiled `FileDescriptorSet`.
//!
//! [`definitions_from_descriptor`] (behind
//! [`ServiceDefinition::from_fds`](crate::build::ServiceDefinition::from_fds))
//! decodes a `FileDescriptorSet` (as produced by `protox` / `protoc`), walks each
//! service's methods, reads the `google.api.http` method-options extension, and
//! builds one [`ServiceDefinition`](crate::build::ServiceDefinition) per service (its
//! `module` set to the proto package, or the snake-cased trait name when the
//! package is empty).
//!
//! This removes the need to hand-write [`HttpRule`](crate::build::HttpRule)s: the
//! bindings come straight from the proto annotations.
//!
//! # Type mapping
//!
//! Like `pbjson`, the generated code is meant to be `include!`d into the same
//! module as the `prost`-generated messages (beside `{package}.serde.rs`), so
//! message types are referenced by their **package-relative** Rust path — no
//! module root is supplied. A request/response message in the service's own
//! package is referenced by its simple name; a message in another package is
//! reached with `super::` hops and the intervening package modules, matching the
//! layout `prost`/`pbjson` produce.

use std::collections::VecDeque;

use foldhash::{HashMap, HashMapExt};
use http_path_template::{Grammar, PathTemplate};
use prost_reflect::{
    DescriptorPool, DynamicMessage, ExtensionDescriptor, FieldDescriptor, Kind, MessageDescriptor, MethodDescriptor, ServiceDescriptor,
    Value,
};
use routerama::HttpMethod;

use super::binding::Binding;
use super::descriptor_error::DescriptorError;
use super::descriptor_options::DescriptorOptions;
use super::http_rule::{HttpRule, ScopedTypePath};
use super::request_body::RequestBody;
use super::response_body::ResponseBody;
use super::service_definition::{ServiceDefinition, prost_snake_identifier, prost_type_identifier};
use super::service_method::{QueryFields, ServiceMethod};
use crate::transcode::is_special_float_name;

/// Decodes every annotated service in `descriptor_set` into a
/// [`ServiceDefinition`], its `module` set to the service's proto package (or
/// the snake-cased trait name when the package is empty).
///
/// Backs [`ServiceDefinition::from_fds`]. Only services whose package is
/// covered by `options.packages()` are included (empty means all); message
/// request/response types are resolved to Rust paths relative to each service's
/// own package (after consulting `options.extern_paths()`).
///
/// # Errors
///
/// Returns a [`DescriptorError`] if the descriptor bytes cannot be decoded, a
/// method's annotation is malformed, an annotated method is client-streaming or
/// bidirectional (which cannot be transcoded), a path template fails to parse,
/// request field names conflict, a path variable does not target a supported field, or a `body` /
/// `response_body` names a field the request / response message does not have.
pub(crate) fn definitions_from_descriptor(
    descriptor_set: &[u8],
    options: &DescriptorOptions,
) -> Result<Vec<ServiceDefinition>, DescriptorError> {
    let pool = DescriptorPool::decode(descriptor_set).map_err(DescriptorError::decode)?;
    let http_ext = pool.get_extension_by_name("google.api.http");
    let prefixes = options.packages();

    let mut definitions = Vec::new();
    for service in pool.services() {
        if !matches_prefix(&service, prefixes) {
            continue;
        }

        let package = service.package_name().to_owned();
        let mut definition = ServiceDefinition::new(service.name(), service_leading_comment(&service));
        if !package.is_empty() {
            definition.set_module_name(&package);
        }
        #[cfg(any(test, feature = "build-openapi"))]
        let mut openapi = super::openapi::Builder::default();
        let mut has_methods = false;
        for method in service.methods() {
            let input = method.input();
            let output = method.output();
            let Some(mut rule) = read_http_rule(method.name(), &method.options(), http_ext.as_ref(), &input, &output)? else {
                continue;
            };
            validate_path_fields(method.name(), &rule, &input)?;

            // Server-streaming is transcoded to a streamed JSON body; client-
            // streaming and bidirectional RPCs have no REST mapping.
            if method.is_client_streaming() {
                return Err(DescriptorError::streaming(method.full_name()));
            }

            let query_fields = validate_query_fields(method.full_name(), &input)?;
            let request_type = relative_type_path(input.full_name(), &package, options.extern_paths());
            // Only an explicit override can start with `self`. Request paths
            // starting with `super` still count from the service package.
            let request_type = if path_root(&request_type) == "self" {
                ScopedTypePath::Transcoder(request_type)
            } else {
                ScopedTypePath::Service(request_type)
            };
            let response_type = relative_type_path(output.full_name(), &package, options.extern_paths());
            let doc = method_leading_comment(&method);

            // Classify every path variable that targets an `enum` field, so the
            // transcoder can accept the value by name as well as by number. Only
            // enum fields need this: scalar/`bytes`/`optional` fields are resolved
            // from their Rust type by `parse_path_field`.
            for path in rule.path_variable_field_paths() {
                if let Some(enum_type) = enum_field_rust_type(&input, &path, &package, options.extern_paths()) {
                    rule.add_descriptor_enum(path, enum_type);
                }
            }

            #[cfg(any(test, feature = "build-openapi"))]
            {
                for route in &rule.clone().lower() {
                    openapi.add_operation(route, &input, &output, method.is_server_streaming());
                }
            }

            definition.methods.push(ServiceMethod::new(
                rule,
                request_type,
                response_type,
                method.is_server_streaming(),
                doc,
                Some(query_fields),
            ));
            has_methods = true;
        }

        if has_methods {
            #[cfg(any(test, feature = "build-openapi"))]
            definition.set_openapi(openapi);
            definitions.push(definition);
        }
    }

    Ok(definitions)
}

fn field_names(field: &FieldDescriptor) -> impl Iterator<Item = &str> + Clone {
    std::iter::once(field.name()).chain((field.name() != field.json_name()).then(|| field.json_name()))
}

fn validate_field_names(rpc: &str, message: &MessageDescriptor, queryable: bool) -> Result<(), DescriptorError> {
    let mut fields = HashMap::new();
    for field in message.fields() {
        if queryable && field.json_name().contains('.') {
            return Err(DescriptorError::request_field_conflict(
                rpc,
                format!(
                    "JSON name `{}` of field `{}` contains the query path separator `.`",
                    field.json_name(),
                    field.full_name()
                ),
            ));
        }
        for name in field_names(&field) {
            if let Some(previous) = fields.insert(name.to_owned(), field.name().to_owned()) {
                return Err(DescriptorError::request_field_conflict(
                    rpc,
                    format!(
                        "fields `{previous}` and `{}` on request message `{}` both accept `{name}`",
                        field.name(),
                        message.full_name()
                    ),
                ));
            }
        }
    }
    Ok(())
}

/// Message IDs let recursive and shared child types reuse the same mappings.
fn enqueue_message(message: MessageDescriptor, ids: &mut HashMap<String, usize>, messages: &mut VecDeque<MessageDescriptor>) -> usize {
    let next_id = ids.len();
    *ids.entry(message.full_name().to_owned()).or_insert_with(|| {
        messages.push_back(message);
        next_id
    })
}

fn validate_query_fields(rpc: &str, input: &MessageDescriptor) -> Result<QueryFields, DescriptorError> {
    let mut table = QueryFields::default();
    let mut messages = VecDeque::from([input.clone()]);
    let mut list_elements = Vec::new();
    let mut ids = HashMap::from_iter([(input.full_name().to_owned(), 0)]);
    while let Some(message) = messages.pop_front() {
        let id = ids[message.full_name()];
        validate_field_names(rpc, &message, true)?;
        for field in message.fields() {
            if field.name() != field.json_name() {
                table.aliases.push((id, field.name().to_owned(), field.json_name().to_owned()));
            }
            // A synthetic map entry consumes one arbitrary key. Its key field
            // is always scalar, so only the value can contribute transitions.
            let names = field_names(&field).map(|name| (!message.is_map_entry()).then(|| name.to_owned()));
            match field.kind() {
                Kind::Message(child) if field.is_list() => list_elements.push(child),
                Kind::Message(child) => {
                    let child_id = enqueue_message(child, &mut ids, &mut messages);
                    table.messages.extend(names.map(|name| (id, name, child_id, field.is_map())));
                }
                Kind::Enum(enumeration) => {
                    for value in enumeration.values() {
                        if is_special_float_name(value.name()) {
                            table
                                .values
                                .extend(names.clone().map(|name| (id, name, value.name().to_owned(), value.number())));
                        }
                    }
                }
                _ => {}
            }
        }
    }
    // Lists are not query paths. Walk their subtrees only after all queryable
    // messages have IDs, since an element type can also be a singular field.
    for element in list_elements {
        // #[gamma::skip(call_result.default, tag = "equivalent", reason = "default_after still queues the list element; its ID is unused")]
        enqueue_message(element, &mut ids, &mut messages);
    }
    while let Some(message) = messages.pop_front() {
        validate_field_names(rpc, &message, false)?;
        for field in message.fields() {
            if let Kind::Message(child) = field.kind() {
                // #[gamma::skip(call_result.default, tag = "equivalent", reason = "default_after still queues the child; its ID is unused outside query paths")]
                enqueue_message(child, &mut ids, &mut messages);
            }
        }
    }
    Ok(table)
}

/// Returns `true` if `service`'s fully-qualified proto name is covered by one of
/// `prefixes` (matched on proto path segment boundaries, e.g. `.library` matches
/// service `.library.Library`). An empty `prefixes` slice matches every service.
pub(crate) fn matches_prefix(service: &ServiceDescriptor, prefixes: &[String]) -> bool {
    if prefixes.is_empty() {
        return true;
    }
    let full = format!(".{}", service.full_name());
    prefixes.iter().any(|prefix| {
        let prefix = format!(".{}", prefix.trim_start_matches('.'));
        full == prefix || full.starts_with(&format!("{prefix}."))
    })
}

/// Reads a method's proto leading comment from its file's `SourceCodeInfo`, if
/// present.
///
/// Source info is only populated when the descriptor set was compiled with it
/// (e.g. `protox`'s `include_source_info(true)` or `protoc`'s
/// `--include_source_info`); otherwise this returns `None` and the generated
/// method carries no doc comment. The returned comment has its trailing
/// whitespace trimmed but keeps each line's protobuf-style leading space.
fn method_leading_comment(method: &MethodDescriptor) -> Option<String> {
    // `MethodDescriptor::path` yields this method's file-relative
    // `[FileDescriptorProto.service (6), <service>, ServiceDescriptorProto.method (2), <method>]`.
    leading_comment(method.parent_service().parent_file_descriptor_proto(), method.path())
}

/// Reads a service's proto leading comment from its file's `SourceCodeInfo`, if
/// present. Behaves like [`method_leading_comment`] for the service element.
fn service_leading_comment(service: &ServiceDescriptor) -> Option<String> {
    // `ServiceDescriptor::path` yields the file-relative
    // `[FileDescriptorProto.service (6), <service>]`.
    leading_comment(service.parent_file_descriptor_proto(), service.path())
}

/// Finds the leading comment at the file-relative `SourceCodeInfo` `path` in
/// `file`, trimmed of trailing whitespace (each line keeps its protobuf-style
/// leading space), or `None` when absent or blank.
fn leading_comment(file: &prost_reflect::prost_types::FileDescriptorProto, path: &[i32]) -> Option<String> {
    let comment = file
        .source_code_info
        .as_ref()?
        .location
        .iter()
        .find(|location| location.path == path)?
        .leading_comments
        .as_deref()?;

    let trimmed = comment.trim_end();
    if trimmed.trim().is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

pub(crate) fn read_http_rule(
    rpc: &str,
    options: &DynamicMessage,
    http_ext: Option<&ExtensionDescriptor>,
    input: &MessageDescriptor,
    output: &MessageDescriptor,
) -> Result<Option<HttpRule>, DescriptorError> {
    let Some(ext) = http_ext else {
        return Ok(None);
    };
    if !options.has_extension(ext) {
        return Ok(None);
    }

    let value = options.get_extension(ext);
    let message = value
        .as_message()
        .ok_or_else(|| DescriptorError::malformed(rpc, "http annotation is not a message"))?;

    let mut rule = read_rule(rpc, message, input, output)?;

    let additional = message.get_field_by_name("additional_bindings");
    if let Some(list) = additional.as_deref().and_then(Value::as_list) {
        for entry in list {
            let entry_message = entry
                .as_message()
                .ok_or_else(|| DescriptorError::malformed(rpc, "additional_binding is not a message"))?;
            rule = rule.add_binding(read_binding(rpc, entry_message, input, output)?);
        }
    }

    Ok(Some(rule))
}

fn read_rule(
    rpc: &str,
    message: &DynamicMessage,
    input: &MessageDescriptor,
    output: &MessageDescriptor,
) -> Result<HttpRule, DescriptorError> {
    let (method, pattern) = read_pattern(rpc, message)?;
    let template = parse_template(rpc, &pattern)?;
    let mut request_body = read_body(message);
    let mut response_body = read_response_body(message);
    canonicalize_body_field(rpc, &mut request_body, input)?;
    let response_body_default = canonicalize_response_body_field(rpc, &mut response_body, output)?;
    Ok(HttpRule::new(rpc, method, template)
        .request_body(request_body)
        .response_body(response_body)
        .with_response_body_default(response_body_default))
}

fn read_binding(
    rpc: &str,
    message: &DynamicMessage,
    input: &MessageDescriptor,
    output: &MessageDescriptor,
) -> Result<Binding, DescriptorError> {
    if message
        .get_field_by_name("additional_bindings")
        .as_deref()
        .and_then(Value::as_list)
        .is_some_and(|list| !list.is_empty())
    {
        return Err(DescriptorError::malformed(
            rpc,
            "additional_bindings may not be nested inside another additional binding",
        ));
    }
    let (method, pattern) = read_pattern(rpc, message)?;
    let template = parse_template(rpc, &pattern)?;
    let mut request_body = read_body(message);
    let mut response_body = read_response_body(message);
    canonicalize_body_field(rpc, &mut request_body, input)?;
    let response_body_default = canonicalize_response_body_field(rpc, &mut response_body, output)?;
    Ok(Binding::new(method, template)
        .request_body(request_body)
        .response_body(response_body)
        .with_response_body_default(response_body_default))
}

/// Verifies that a `body: "field"` names an actual field of the request
/// `message`, so a typo is caught at build time rather than silently
/// mis-transcoding at run time. `body: "*"` and no body need no field.
fn canonicalize_body_field(rpc: &str, body: &mut RequestBody, message: &MessageDescriptor) -> Result<(), DescriptorError> {
    if let RequestBody::Field(field) = body {
        require_field(rpc, field, message, "body")?.json_name().clone_into(field);
    }
    Ok(())
}

/// Verifies that a `response_body: "field"` names an actual field of the
/// response `message`, rewrites it to its canonical JSON name, and returns the
/// proto3-JSON literal to emit when that field holds its default value. An
/// empty/absent `response_body` (the whole message) needs no field and returns
/// `None`.
fn canonicalize_response_body_field(
    rpc: &str,
    body: &mut ResponseBody,
    message: &MessageDescriptor,
) -> Result<Option<String>, DescriptorError> {
    let ResponseBody::Field(field) = body else {
        return Ok(None);
    };
    let descriptor = require_field(rpc, field, message, "response_body")?;
    descriptor.json_name().clone_into(field);
    Ok(Some(response_body_default_json(&descriptor)))
}

/// The proto3-JSON literal a `response_body` field serializes to when it holds
/// its default value.
///
/// pbjson omits default-valued fields when serializing, so a selected field at
/// its default would otherwise appear absent from the response. Emitting this
/// literal instead matches the value a proto3-JSON gateway returns.
fn response_body_default_json(field: &FieldDescriptor) -> String {
    if field.is_list() {
        return "[]".to_owned();
    }
    if field.is_map() {
        return "{}".to_owned();
    }
    // Message fields and `optional`/proto2 scalars carry explicit presence: an
    // unset value is represented as JSON `null`. Messages route through the
    // `Kind::Message` arm so the match, not a shared early return, owns that case.
    match field.kind() {
        Kind::Message(_) => "null".to_owned(),
        _ if field.supports_presence() => "null".to_owned(),
        Kind::Bool => "false".to_owned(),
        Kind::String | Kind::Bytes => "\"\"".to_owned(),
        // 64-bit integers are proto3-JSON strings; every other numeric is a bare number.
        Kind::Int64 | Kind::Uint64 | Kind::Sint64 | Kind::Fixed64 | Kind::Sfixed64 => "\"0\"".to_owned(),
        Kind::Double | Kind::Float | Kind::Int32 | Kind::Uint32 | Kind::Sint32 | Kind::Fixed32 | Kind::Sfixed32 => "0".to_owned(),
        Kind::Enum(descriptor) => format!("\"{}\"", descriptor.default_value().name()),
    }
}

/// Returns an [`DescriptorError`] unless `message` has a field named `field`
/// (matched by either its proto or JSON name). `kind` is the annotation key
/// (`body` / `response_body`) for the diagnostic.
fn require_field(rpc: &str, field: &str, message: &MessageDescriptor, kind: &str) -> Result<FieldDescriptor, DescriptorError> {
    message
        .get_field_by_name(field)
        .or_else(|| message.get_field_by_json_name(field))
        .ok_or_else(|| DescriptorError::unknown_field(rpc, kind, field, message.full_name()))
}

fn validate_path_fields(rpc: &str, rule: &HttpRule, request: &MessageDescriptor) -> Result<(), DescriptorError> {
    for path in rule.path_variable_field_paths() {
        validate_path_field(rpc, &path, request)?;
    }
    Ok(())
}

fn validate_path_field(rpc: &str, path: &[String], request: &MessageDescriptor) -> Result<(), DescriptorError> {
    let field_path = path.join(".");
    let mut message = request.clone();
    for (index, segment) in path.iter().enumerate() {
        let field = message
            .get_field_by_name(segment)
            .ok_or_else(|| DescriptorError::unknown_field(rpc, "path variable", &field_path, message.full_name()))?;
        let leaf = index + 1 == path.len();

        if field.is_list() || field.is_map() {
            return Err(DescriptorError::malformed(
                rpc,
                &format!("path variable `{field_path}` targets repeated or map field `{segment}`"),
            ));
        }
        if field.containing_oneof().is_some_and(|oneof| !oneof.is_synthetic()) {
            return Err(DescriptorError::malformed(
                rpc,
                &format!("path variable `{field_path}` targets oneof field `{segment}`"),
            ));
        }

        match (leaf, field.kind()) {
            (false, Kind::Message(nested)) => message = nested,
            (false, _) => {
                return Err(DescriptorError::malformed(
                    rpc,
                    &format!("path variable `{field_path}` descends through non-message field `{segment}`"),
                ));
            }
            (true, Kind::Message(_)) => {
                return Err(DescriptorError::malformed(
                    rpc,
                    &format!("path variable `{field_path}` must end at a primitive or enum field"),
                ));
            }
            (true, _) => {}
        }
    }
    Ok(())
}

fn parse_template<'a>(rpc: &str, pattern: &'a str) -> Result<PathTemplate<'a>, DescriptorError> {
    PathTemplate::parse(pattern, Grammar::default()).map_err(|source| DescriptorError::template(rpc, pattern, source))
}

fn read_pattern(rpc: &str, message: &DynamicMessage) -> Result<(HttpMethod, String), DescriptorError> {
    for field in ["get", "put", "post", "delete", "patch"] {
        if message.has_field_by_name(field) {
            let value = message.get_field_by_name(field);
            let pattern = value
                .as_deref()
                .and_then(Value::as_str)
                .ok_or_else(|| DescriptorError::malformed(rpc, "pattern is not a string"))?
                .to_owned();
            let method = match field {
                "get" => HttpMethod::GET,
                "put" => HttpMethod::PUT,
                "post" => HttpMethod::POST,
                "delete" => HttpMethod::DELETE,
                _ => HttpMethod::PATCH,
            };
            return Ok((method, pattern));
        }
    }

    if message.has_field_by_name("custom") {
        let value = message.get_field_by_name("custom");
        let custom = value
            .as_deref()
            .and_then(Value::as_message)
            .ok_or_else(|| DescriptorError::malformed(rpc, "custom pattern is not a message"))?;
        let kind = field_str(custom, "kind")
            .filter(|k| !k.is_empty())
            .ok_or_else(|| DescriptorError::malformed(rpc, "custom pattern has no kind"))?;
        let path = field_str(custom, "path")
            .filter(|p| !p.is_empty())
            .ok_or_else(|| DescriptorError::malformed(rpc, "custom pattern has no path"))?;
        let method =
            HttpMethod::custom(kind).map_err(|error| DescriptorError::malformed(rpc, &format!("invalid custom HTTP method: {error}")))?;
        return Ok((method, path.to_owned()));
    }

    Err(DescriptorError::no_pattern(rpc))
}

fn read_body(message: &DynamicMessage) -> RequestBody {
    match field_str(message, "body") {
        Some("") | None => RequestBody::None,
        Some("*") => RequestBody::Whole,
        Some(field) => RequestBody::Field(field.to_owned()),
    }
}

fn read_response_body(message: &DynamicMessage) -> ResponseBody {
    match field_str(message, "response_body") {
        Some("") | None => ResponseBody::Whole,
        Some(field) => ResponseBody::Field(field.to_owned()),
    }
}

/// Reads a string field's value, returning `None` for absent or non-string
/// fields. The borrow is copied out, so the returned `&str` is owned by `_`.
fn field_str<'m>(message: &'m DynamicMessage, field: &str) -> Option<&'m str> {
    // `get_field_by_name` yields `Some(Cow::Borrowed(..))` for a field stored on
    // the message and `Cow::Owned(default)` for an unset field; only
    // explicitly-present string values are reported.
    match message.get_field_by_name(field) {
        Some(std::borrow::Cow::Borrowed(value)) => value.as_str(),
        _ => None,
    }
}

/// Walks the dotted `field_path` from the `request` message to its leaf field
/// and, if that leaf is a proto `enum`, resolves its Rust type. Explicit
/// overrides are named from the dispatcher, not the service package.
///
/// Non-leaf segments must be message fields (a path variable cannot descend
/// through a scalar); the walk stops — yielding `None` — if a segment is missing
/// or a non-leaf segment is not a message, which the descriptor validation and
/// template parsing already guard against.
fn enum_field_rust_type(
    request: &MessageDescriptor,
    field_path: &[String],
    package: &str,
    extern_paths: &[(String, String)],
) -> Option<ScopedTypePath> {
    let mut current = request.clone();
    for (index, segment) in field_path.iter().enumerate() {
        let field = current.get_field_by_name(segment)?;
        if index + 1 == field_path.len() {
            return match field.kind() {
                Kind::Enum(descriptor) => Some(match resolve_extern(descriptor.full_name(), extern_paths) {
                    Some(path) => ScopedTypePath::Transcoder(path),
                    None => ScopedTypePath::Service(package_type_path(descriptor.full_name(), package)),
                }),
                _ => None,
            };
        }
        current = match field.kind() {
            Kind::Message(message) => message,
            _ => return None,
        };
    }
    None
}

/// Resolves a message's fully-qualified proto name to a Rust type path.
///
/// `extern_paths` (proto path → Rust path) is consulted first, longest proto
/// prefix winning, so well-known types or types generated in another crate can
/// be redirected. Otherwise the type is resolved to a Rust path relative to
/// `package` (the service's package), matching `prost`/`pbjson` layout: a type
/// in the service's own package resolves to its simple name; a type in another
/// package is reached with one `super::` per remaining segment of `package`,
/// followed by the intervening package modules (snake-cased) and the type name.
fn relative_type_path(full_name: &str, package: &str, extern_paths: &[(String, String)]) -> String {
    resolve_extern(full_name, extern_paths).unwrap_or_else(|| package_type_path(full_name, package))
}

fn package_type_path(full_name: &str, package: &str) -> String {
    let type_segs: Vec<&str> = full_name.split('.').filter(|s| !s.is_empty()).collect();
    let pkg_segs: Vec<&str> = package.split('.').filter(|s| !s.is_empty()).collect();
    let shared = pkg_segs.iter().zip(&type_segs).take_while(|(a, b)| a == b).count();

    let mut out = String::new();
    for _ in 0..(pkg_segs.len() - shared) {
        out.push_str("super::");
    }

    let rest = &type_segs[shared..];
    for (idx, seg) in rest.iter().enumerate() {
        if idx + 1 < rest.len() {
            out.push_str(&prost_snake_identifier(seg));
            out.push_str("::");
        } else {
            out.push_str(&prost_type_identifier(seg));
        }
    }
    out
}

/// Applies the longest matching `extern_paths` override to `full_name`.
///
/// An exact match yields the mapped Rust path directly; a package-prefix match
/// appends the remaining proto segments (module segments snake-cased, the final
/// type name kept) to the mapped Rust path.
fn resolve_extern(full_name: &str, extern_paths: &[(String, String)]) -> Option<String> {
    let type_segs: Vec<&str> = full_name.split('.').filter(|s| !s.is_empty()).collect();

    let mut best: Option<(usize, &str)> = None;
    for (proto_path, rust_path) in extern_paths {
        let proto_segs: Vec<&str> = proto_path.split('.').filter(|s| !s.is_empty()).collect();
        if proto_segs.len() <= type_segs.len()
            && type_segs[..proto_segs.len()] == proto_segs[..]
            && best.is_none_or(|(len, _)| proto_segs.len() > len)
        {
            best = Some((proto_segs.len(), rust_path));
        }
    }

    let (matched_len, rust_path) = best?;
    // Root a bare extern path (e.g. `prost_types::Empty` -> `::prost_types::Empty`)
    // so the transcoder, emitted at an outer scope, can tell an extern override
    // apart from a package-relative type and not module-qualify it.
    let mut out = root_path(rust_path);
    let rest = &type_segs[matched_len..];
    for (idx, seg) in rest.iter().enumerate() {
        out.push_str("::");
        if idx + 1 < rest.len() {
            out.push_str(&prost_snake_identifier(seg));
        } else {
            out.push_str(&prost_type_identifier(seg));
        }
    }
    Some(out)
}

fn path_root(path: &str) -> &str {
    path.split_once("::").map_or(path, |(root, _)| root).trim()
}

/// Prefixes `::` to a Rust path unless it is already rooted (`::`, `crate`,
/// `super`, `self`, or `$crate`), so a bare crate-name path becomes absolute.
fn root_path(path: &str) -> String {
    let rooted = matches!(path_root(path), "" | "crate" | "super" | "self" | "$crate");
    if rooted { path.to_owned() } else { format!("::{path}") }
}

#[test]
fn rooted_descriptor_paths_allow_leading_whitespace() {
    for path in [
        " ::external::Type",
        " crate::Type",
        " super::Type",
        " self::Type",
        " $crate::Type",
        " crate",
    ] {
        assert_eq!(root_path(path), path);
    }
    assert_eq!(root_path("external::Type"), "::external::Type");
}

#[cfg(test)]
#[cfg(not(miri))]
mod tests {
    use std::fs;

    use super::*;
    #[cfg(any(test, feature = "build-openapi"))]
    use crate::build::OpenApiInfo;
    use crate::build::generator::CodegenOptions;
    use crate::build::{Generator, compile_fds, compile_files};

    fn nested_descriptor_pool() -> DescriptorPool {
        use prost_types::field_descriptor_proto::{Label, Type};
        use prost_types::{DescriptorProto, FieldDescriptorProto, FileDescriptorProto, FileDescriptorSet};

        let text_fields = ["get", "body", "response_body"]
            .into_iter()
            .enumerate()
            .map(|(index, name)| FieldDescriptorProto {
                name: Some(name.to_owned()),
                number: Some(i32::try_from(index + 1).expect("the three fixture field positions are representable as i32")),
                label: Some(Label::Optional.into()),
                r#type: Some(Type::String.into()),
                ..Default::default()
            })
            .collect();
        DescriptorPool::from_file_descriptor_set(FileDescriptorSet {
            file: vec![FileDescriptorProto {
                name: Some("nested_fields.proto".to_owned()),
                package: Some("nested_fields".to_owned()),
                syntax: Some("proto3".to_owned()),
                message_type: vec![
                    DescriptorProto {
                        name: Some("Input".to_owned()),
                        field: vec![FieldDescriptorProto {
                            name: Some("nested".to_owned()),
                            number: Some(1),
                            label: Some(Label::Optional.into()),
                            r#type: Some(Type::Message.into()),
                            type_name: Some(".nested_fields.Inner".to_owned()),
                            ..Default::default()
                        }],
                        ..Default::default()
                    },
                    DescriptorProto {
                        name: Some("Inner".to_owned()),
                        ..Default::default()
                    },
                    DescriptorProto {
                        name: Some("Rule".to_owned()),
                        field: text_fields,
                        ..Default::default()
                    },
                ],
                ..Default::default()
            }],
        })
        .expect("the fixture declares its referenced Inner message and unique positive field numbers")
    }

    fn append_descriptor_message(output: &mut Vec<u8>, field: u32, bytes: &[u8]) {
        for mut value in [
            (u64::from(field) << 3) | 2,
            u64::try_from(bytes.len()).expect("the fixture messages are smaller than u64::MAX"),
        ] {
            while value >= 128 {
                output.push(u8::try_from(value & 127).expect("mask bounds the value to seven bits") | 128);
                value >>= 7;
            }
            output.push(u8::try_from(value).expect("the remaining varint value fits seven bits"));
        }
        output.extend_from_slice(bytes);
    }

    #[test]
    fn in_memory_unary_descriptors_emit_unary_not_streaming_transcoders() {
        use prost_reflect::prost::Message as _;
        use prost_types::descriptor_proto::ExtensionRange;
        use prost_types::field_descriptor_proto::{Label, Type};
        use prost_types::{DescriptorProto, FieldDescriptorProto, FileDescriptorProto, MethodDescriptorProto, ServiceDescriptorProto};

        let options_file = FileDescriptorProto {
            name: Some("descriptor.proto".to_owned()),
            package: Some("google.protobuf".to_owned()),
            message_type: vec![DescriptorProto {
                name: Some("MethodOptions".to_owned()),
                extension_range: vec![ExtensionRange {
                    start: Some(1),
                    end: Some(536_870_912),
                    options: None,
                }],
                ..Default::default()
            }],
            ..Default::default()
        };
        let http_file = FileDescriptorProto {
            name: Some("http.proto".to_owned()),
            package: Some("google.api".to_owned()),
            dependency: vec!["descriptor.proto".to_owned()],
            message_type: vec![DescriptorProto {
                name: Some("HttpRule".to_owned()),
                field: vec![FieldDescriptorProto {
                    name: Some("get".to_owned()),
                    number: Some(2),
                    label: Some(Label::Optional.into()),
                    r#type: Some(Type::String.into()),
                    ..Default::default()
                }],
                ..Default::default()
            }],
            extension: vec![FieldDescriptorProto {
                name: Some("http".to_owned()),
                number: Some(72_295_728),
                label: Some(Label::Optional.into()),
                r#type: Some(Type::Message.into()),
                type_name: Some(".google.api.HttpRule".to_owned()),
                extendee: Some(".google.protobuf.MethodOptions".to_owned()),
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut annotation = Vec::new();
        append_descriptor_message(&mut annotation, 2, b"/plain");
        let mut options = Vec::new();
        append_descriptor_message(&mut options, 72_295_728, &annotation);
        let mut method = MethodDescriptorProto {
            name: Some("Fetch".to_owned()),
            input_type: Some(".Input".to_owned()),
            output_type: Some(".Input".to_owned()),
            server_streaming: Some(false),
            ..Default::default()
        }
        .encode_to_vec();
        append_descriptor_message(&mut method, 4, &options);
        let mut service = ServiceDescriptorProto {
            name: Some("Fixture".to_owned()),
            ..Default::default()
        }
        .encode_to_vec();
        append_descriptor_message(&mut service, 2, &method);
        let mut file = FileDescriptorProto {
            name: Some("unary.proto".to_owned()),
            dependency: vec!["http.proto".to_owned()],
            message_type: vec![DescriptorProto {
                name: Some("Input".to_owned()),
                ..Default::default()
            }],
            ..Default::default()
        }
        .encode_to_vec();
        append_descriptor_message(&mut file, 6, &service);
        let mut descriptor_set = Vec::new();
        for file in [options_file.encode_to_vec(), http_file.encode_to_vec(), file] {
            append_descriptor_message(&mut descriptor_set, 1, &file);
        }
        let definitions = ServiceDefinition::from_fds(&descriptor_set, &opts()).unwrap();
        assert_eq!(definitions.len(), 1);
        let output = crate::build::service_definition::generate_transcoder(&definitions);
        let compact: String = output.to_string().split_whitespace().collect();
        assert!(compact.contains("TranscodeResponse::Unary(matchresult"), "{compact}");
        assert_eq!(compact.matches("TranscodeResponse::Streaming(").count(), 1, "{compact}");
        syn::parse2::<syn::File>(output).unwrap();
    }

    #[test]
    fn missing_nested_descriptor_paths_preserve_the_dotted_diagnostic() {
        let pool = nested_descriptor_pool();
        let input = pool.get_message_by_name("nested_fields.Input").unwrap();
        let path = vec!["nested".to_owned(), "absent".to_owned()];
        let error = validate_path_field("Fetch", &path, &input).unwrap_err().to_string();
        assert!(error.contains("nested.absent"), "{error}");
        assert!(error.contains("nested_fields.Inner"), "{error}");
        assert_eq!(enum_field_rust_type(&input, &path, "nested_fields", &[]), None);
        assert_eq!(enum_field_rust_type(&input, &["absent".to_owned()], "nested_fields", &[]), None);
    }

    #[test]
    fn binding_parse_failures_remain_recoverable_before_construction() {
        let pool = nested_descriptor_pool();
        let input = pool.get_message_by_name("nested_fields.Input").unwrap();
        let descriptor = pool.get_message_by_name("nested_fields.Rule").unwrap();
        for (fields, diagnostic) in [
            (vec![], "no URL pattern"),
            (vec![("get", "/{")], "/{"),
            (vec![("get", "/ok"), ("body", "missing_body")], "missing_body"),
            (vec![("get", "/ok"), ("response_body", "missing_response")], "missing_response"),
        ] {
            let mut annotation = DynamicMessage::new(descriptor.clone());
            for (name, value) in fields {
                annotation.set_field_by_name(name, Value::String(value.to_owned()));
            }
            let error = read_binding("Fetch", &annotation, &input, &input).unwrap_err().to_string();
            assert!(error.contains("Fetch"), "{error}");
            assert!(error.contains(diagnostic), "{error}");
        }
    }

    #[cfg_attr(miri, ignore)] // proto compilation and filesystem I/O are unsupported under Miri.
    #[test]
    fn root_path_prefixes_only_unrooted_paths() {
        assert_eq!(root_path("shelf::Book"), "::shelf::Book");
        assert_eq!(root_path("google::protobuf::Empty"), "::google::protobuf::Empty");
        assert_eq!(root_path("::already::Rooted"), "::already::Rooted");
        assert_eq!(root_path("crate"), "crate");
        assert_eq!(root_path("crate::pb::Shelf"), "crate::pb::Shelf");
        assert_eq!(root_path("super"), "super");
        assert_eq!(root_path("super::Sibling"), "super::Sibling");
        assert_eq!(root_path("self"), "self");
        assert_eq!(root_path("self::Nested"), "self::Nested");
        assert_eq!(root_path("$crate::Macro"), "$crate::Macro");
        assert_eq!(root_path("my_crate::Type"), "::my_crate::Type");
        assert_eq!(root_path("superb::Type"), "::superb::Type");
    }

    fn scratch_dir(name: &str) -> tempfile::TempDir {
        tempfile::Builder::new().prefix(name).tempdir().unwrap()
    }

    fn compile_descriptor(name: &str, source: &str, include_annotations: bool) -> Vec<u8> {
        compile_files(&[(&format!("{name}.proto"), source)], include_annotations)
    }

    fn opts() -> DescriptorOptions {
        DescriptorOptions::new()
    }

    #[test]
    fn map_values_and_list_elements_are_checked_for_conflicting_request_names() {
        for container in ["map<string, Entry>", "repeated Entry", "repeated Group"] {
            let source = format!(
                r#"
                syntax = "proto3";
                import "google/api/annotations.proto";
                message Entry {{ string book_id = 1; string other = 2 [json_name = "book_id"]; }}
                message Group {{ Group next = 1; Entry entry = 2; }}
                message Request {{ map<string, string> labels = 1; {container} entries = 2; }}
                service Books {{ rpc Get(Request) returns (Request) {{ option (google.api.http) = {{ post: "/books" body: "*" }}; }} }}
            "#
            );
            let descriptor = compile_descriptor("container_conflict", &source, true);
            let error = ServiceDefinition::from_fds(descriptor, &opts()).unwrap_err();
            assert!(error.is_request_field_conflict());
            assert_eq!(
                error.to_string(),
                "RPC `Books.Get` has conflicting request fields: fields `book_id` and `other` on request message `Entry` both accept `book_id`"
            );
        }
    }

    #[test]
    fn list_only_messages_do_not_generate_query_lookups() {
        let descriptor = compile_descriptor(
            "list_only",
            r#"
            syntax = "proto3";
            import "google/api/annotations.proto";
            enum Choice { DEFAULT = 0; INF = 1; }
            message Entry { Entry next = 1; Choice book_state = 2; }
            message Request { repeated Entry items = 1; }
            service Books { rpc Get(Request) returns (Request) { option (google.api.http) = { get: "/books" }; } }
        "#,
            true,
        );
        let code = generated(&descriptor, &opts());
        assert!(!code.contains("match (message , field)"));
        assert!(!code.contains("match (message , field , value)"));
    }

    #[test]
    fn enum_lookup_follows_recursive_message_aliases_and_map_values_but_not_lists() {
        for (nested, expected) in [("", false), ("Node child_node = 2;", true)] {
            let source = format!(
                r#"
                syntax = "proto3";
                import "google/api/annotations.proto";
                enum Choice {{ DEFAULT = 0; INF = 1; NaN = 2; INFINITY = 3; }}
                message Node {{ Choice nested = 1; Node next = 2; }}
                message Request {{
                    Choice genre = 1 [json_name = "genre name"];
                    {nested}
                    map<string, Node> entries = 3;
                    repeated Node items = 4;
                    map<string, string> labels = 5;
                }}
                service Books {{ rpc Get(Request) returns (Request) {{ option (google.api.http) = {{ get: "/books" }}; }} }}
            "#
            );
            let descriptor = compile_descriptor("choices", &source, true);
            let services = ServiceDefinition::from_fds(&descriptor, &opts()).unwrap();
            let table = services[0].methods[0].query_fields.as_ref().unwrap();
            assert_eq!(
                table.messages,
                if expected {
                    vec![
                        (0, Some("child_node".into()), 1, false),
                        (0, Some("childNode".into()), 1, false),
                        (0, Some("entries".into()), 2, true),
                        (0, Some("labels".into()), 3, true),
                        (1, Some("next".into()), 1, false),
                        (2, None, 1, false),
                    ]
                } else {
                    vec![
                        (0, Some("entries".into()), 1, true),
                        (0, Some("labels".into()), 2, true),
                        (1, None, 3, false),
                        (3, Some("next".into()), 3, false),
                    ]
                }
            );
            let mut aliases = vec![(0, "genre".to_owned(), "genre name".to_owned())];
            if expected {
                aliases.push((0, "child_node".to_owned(), "childNode".to_owned()));
            }
            assert_eq!(table.aliases, aliases);
            let code = generated(&descriptor, &opts());
            assert!(code.contains(r#"(0usize , "genre") => "genre name""#), "{code}");
            for (name, number) in [("INF", "1"), ("NaN", "2"), ("INFINITY", "3")] {
                for field in ["genre", "genre name"] {
                    assert!(
                        code.contains(&format!(
                            "(0usize , \"{field}\" , \"{name}\") => :: core :: option :: Option :: Some ({number}i32)"
                        )),
                        "{code}"
                    );
                }
            }
            assert!(!code.contains("\"DEFAULT\""));
            assert_eq!(code.contains("\"childNode\""), expected);
        }
    }

    #[test]
    fn flat_enum_lookup_does_not_walk_message_paths() {
        let descriptor = compile_descriptor(
            "flat",
            r#"
            syntax = "proto3";
            import "google/api/annotations.proto";
            enum Choice { DEFAULT = 0; NAN = 1; }
            message Request { Choice genre = 1; }
            service Books { rpc Get(Request) returns (Request) { option (google.api.http) = { get: "/books" }; } }
        "#,
            true,
        );
        let code = generated(&descriptor, &opts());
        assert!(code.contains("(0usize , \"genre\" , \"NAN\")"), "{code}");
        assert!(!code.contains("match (message , field)"));
        let ordinary = generated(&valid_descriptor(), &opts());
        assert!(!ordinary.contains("match (message , field , value)"));
        assert!(!ordinary.contains("match (message , field)"));
    }

    #[test]
    fn nested_lookup_is_generated_for_maps_aliases_or_ambiguous_enums() {
        for (field, needs_lookup) in [
            ("map<string, string> labels = 1", true),
            ("Choice genre = 1", true),
            (r#"string book_id = 1 [json_name = "record_key"]"#, true),
            ("string book_id = 1", true),
            ("string title = 1", false),
        ] {
            let source = format!(
                r#"
                syntax = "proto3";
                import "google/api/annotations.proto";
                enum Choice {{ DEFAULT = 0; NAN = 1; }}
                message Entry {{ {field}; }}
                message Request {{ Entry entry = 1; }}
                service Books {{ rpc Get(Request) returns (Request) {{ option (google.api.http) = {{ get: "/books" }}; }} }}
            "#
            );
            let code = generated(&compile_descriptor("nested_lookup", &source, true), &opts());
            assert_eq!(
                code.contains(r#"(0usize , "entry") => :: core :: option :: Option :: Some ((1usize , false))"#),
                needs_lookup,
                "{field}: {code}"
            );
        }
    }

    /// Concatenates generated code with the default code-generation options.
    fn generated(bytes: &[u8], options: &DescriptorOptions) -> String {
        render(bytes, options, Generator::new())
    }

    /// Concatenates generated traits, bridges, and the top-level transcoder.
    fn render(bytes: &[u8], options: &DescriptorOptions, mut generator: Generator) -> String {
        generator.add_all(definitions_from_descriptor(bytes, options).expect("definitions decode"));
        let (transcoder, outputs) = generator.generate().unwrap();
        let mut code: String = outputs
            .iter()
            .map(|service| {
                let mut code = service.service_trait().to_string();
                if let Some(bridge) = service.tonic_bridge() {
                    code.push('\n');
                    code.push_str(&bridge.to_string());
                }
                code
            })
            .collect::<Vec<_>>()
            .join("\n");
        code.push('\n');
        code.push_str(&transcoder.to_string());
        code
    }

    fn valid_descriptor() -> Vec<u8> {
        compile_descriptor(
            "valid_annotations",
            r#"
                syntax = "proto3";
                package library;

                import "google/api/annotations.proto";

                message Request {
                  string name = 1;
                  string item = 2;
                  string patch = 3;
                }

                message Response {
                  string item = 1;
                }

                service Library {
                  rpc Get(Request) returns (Response) {
                    option (google.api.http) = {
                      get: "/v1/items/{name}"
                      response_body: "item"
                      additional_bindings {
                        get: "/v1/alternate/{name=items/*}"
                      }
                    };
                  }

                  rpc Post(Request) returns (Response) {
                    option (google.api.http) = {
                      post: "/v1/items"
                      body: "*"
                    };
                  }

                  rpc Put(Request) returns (Response) {
                    option (google.api.http) = {
                      put: "/v1/items/{name}"
                      body: "item"
                    };
                  }

                  rpc Delete(Request) returns (Response) {
                    option (google.api.http) = {
                      delete: "/v1/items/{name}"
                    };
                  }

                  rpc Patch(Request) returns (Response) {
                    option (google.api.http) = {
                      patch: "/v1/items/{name}"
                      body: "patch"
                    };
                  }

                  rpc Custom(Request) returns (Response) {
                    option (google.api.http) = {
                      custom {
                        kind: "HEAD"
                        path: "/v1/items/{name}:head"
                      }
                    };
                  }

                  rpc NoAnnotation(Request) returns (Response);
                }
            "#,
            true,
        )
    }

    #[cfg_attr(miri, ignore)] // proto compilation and filesystem I/O are unsupported under Miri.
    #[test]
    fn unknown_body_field_is_rejected() {
        let descriptor = compile_descriptor(
            "unknown_body_field",
            r#"
                syntax = "proto3";
                package badbody;
                import "google/api/annotations.proto";
                message Req { string name = 1; }
                message Resp { string item = 1; }
                service S {
                  rpc Put(Req) returns (Resp) {
                    option (google.api.http) = { put: "/v1/x/{name}" body: "missing" };
                  }
                }
            "#,
            true,
        );
        let err = definitions_from_descriptor(&descriptor, &DescriptorOptions::new()).expect_err("unknown body field is rejected");
        let message = err.to_string();
        assert!(message.contains("`body`"), "{message}");
        assert!(message.contains("missing"), "{message}");
    }

    #[cfg_attr(miri, ignore)] // proto compilation and filesystem I/O are unsupported under Miri.
    #[test]
    fn unknown_response_body_field_is_rejected() {
        let descriptor = compile_descriptor(
            "unknown_response_body_field",
            r#"
                syntax = "proto3";
                package badresp;
                import "google/api/annotations.proto";
                message Req { string name = 1; }
                message Resp { string item = 1; }
                service S {
                  rpc Get(Req) returns (Resp) {
                    option (google.api.http) = { get: "/v1/x/{name}" response_body: "nope" };
                  }
                }
            "#,
            true,
        );
        let err = definitions_from_descriptor(&descriptor, &DescriptorOptions::new()).expect_err("unknown response_body field is rejected");
        let message = err.to_string();
        assert!(message.contains("`response_body`"), "{message}");
        assert!(message.contains("nope"), "{message}");
    }

    #[cfg_attr(miri, ignore)] // proto compilation and filesystem I/O are unsupported under Miri.
    #[test]
    fn nested_additional_bindings_are_rejected() {
        let descriptor = compile_descriptor(
            "nested_additional_bindings",
            r#"
                syntax = "proto3";
                package nestedbind;
                import "google/api/annotations.proto";
                message Req { string name = 1; }
                message Resp { string item = 1; }
                service S {
                  rpc Get(Req) returns (Resp) {
                    option (google.api.http) = {
                      get: "/v1/x/{name}"
                      additional_bindings {
                        get: "/v1/y/{name}"
                        additional_bindings {
                          get: "/v1/z/{name}"
                        }
                      }
                    };
                  }
                }
            "#,
            true,
        );
        let err = definitions_from_descriptor(&descriptor, &DescriptorOptions::new()).expect_err("nested additional_bindings are rejected");
        assert!(err.to_string().contains("additional_bindings may not be nested"), "{err}");
    }

    #[cfg_attr(miri, ignore)] // proto compilation and filesystem I/O are unsupported under Miri.
    #[test]
    fn snake_case_body_field_is_accepted() {
        let descriptor = compile_descriptor(
            "snake_case_body",
            r#"
                syntax = "proto3";
                package snakebody;
                import "google/api/annotations.proto";
                message Req { string page_size = 1; }
                message Resp { string next_page_token = 1; }
                service S {
                  rpc Update(Req) returns (Resp) {
                    option (google.api.http) = { post: "/v1/x" body: "page_size" response_body: "next_page_token" };
                  }
                }
            "#,
            true,
        );
        let definitions =
            definitions_from_descriptor(&descriptor, &DescriptorOptions::new()).expect("snake_case body/response_body fields are accepted");
        assert_eq!(definitions.len(), 1);
        let code = generated(&descriptor, &DescriptorOptions::new()).replace(' ', "");
        assert!(code.contains("RequestBodyKind::Field(\"pageSize\")"), "{code}");
        assert!(code.contains("ResponseBodyKind::Field{name:\"nextPageToken\","), "{code}");
    }

    #[cfg_attr(miri, ignore)] // proto compilation and filesystem I/O are unsupported under Miri.
    #[test]
    fn transcoder_resolves_cross_package_request_types() {
        let files = &[
            (
                "b.proto",
                r#"
                    syntax = "proto3";
                    package b;
                    message Req { string id = 1; }
                    message Resp { string v = 1; }
                "#,
            ),
            (
                "a.proto",
                r#"
                    syntax = "proto3";
                    package a;
                    import "google/api/annotations.proto";
                    import "b.proto";
                    service ASvc {
                      rpc Get(b.Req) returns (b.Resp) { option (google.api.http) = { get: "/v1/x/{id}" }; }
                    }
                "#,
            ),
        ];
        let descriptor = compile_files(files, true);
        let defs = definitions_from_descriptor(&descriptor, &DescriptorOptions::new()).expect("valid annotations");
        let mut generator = Generator::new();
        generator.add_all(defs);
        let transcoder = generator.generate().unwrap().0.to_string();

        assert!(transcoder.contains("b :: Req"), "{transcoder}");
        assert!(transcoder.contains("a :: ASvc"), "{transcoder}");
        assert!(!transcoder.contains("super"), "{transcoder}");
    }

    #[cfg_attr(miri, ignore)] // proto compilation and filesystem I/O are unsupported under Miri.
    #[test]
    fn proto_leading_comments_are_correct_across_multiple_files() {
        let one = (
            "one.proto",
            r#"
                syntax = "proto3";
                package one;
                import "google/api/annotations.proto";
                message R { string id = 1; }
                service AService {
                  // Comment for AService.Get.
                  rpc Get(R) returns (R) { option (google.api.http) = { get: "/one/{id}" }; }
                }
            "#,
        );
        let two = (
            "two.proto",
            r#"
                syntax = "proto3";
                package two;
                import "google/api/annotations.proto";
                message R { string id = 1; }
                service BService {
                  // Comment for BService.Get.
                  rpc Get(R) returns (R) { option (google.api.http) = { get: "/two/{id}" }; }
                }
            "#,
        );
        let descriptor = compile_files(&[one, two], true);
        let definitions = definitions_from_descriptor(&descriptor, &DescriptorOptions::new()).expect("valid annotations");

        let doc_of = |trait_name: &str| {
            definitions
                .iter()
                .find(|d| d.trait_name() == trait_name)
                .expect("service present")
                .generate(CodegenOptions::default())
                .to_string()
        };

        let a = doc_of("AService");
        assert!(a.contains("Comment for AService.Get."), "{a}");
        assert!(!a.contains("Comment for BService.Get."), "{a}");
        let b = doc_of("BService");
        assert!(b.contains("Comment for BService.Get."), "{b}");
        assert!(!b.contains("Comment for AService.Get."), "{b}");
    }

    #[cfg_attr(miri, ignore)] // proto compilation and filesystem I/O are unsupported under Miri.
    #[test]
    fn proto_leading_comments_become_method_docs() {
        let descriptor = compile_descriptor(
            "method_docs",
            r#"
                syntax = "proto3";
                package docs;
                import "google/api/annotations.proto";
                message Req { string name = 1; }
                message Resp { string value = 1; }
                service S {
                  // Fetches a single item by name.
                  // A second line of documentation.
                  rpc Get(Req) returns (Resp) {
                    option (google.api.http) = { get: "/v1/items/{name}" };
                  }
                  rpc List(Req) returns (Resp) {
                    option (google.api.http) = { get: "/v1/items" };
                  }
                }
            "#,
            true,
        );
        let definitions = definitions_from_descriptor(&descriptor, &DescriptorOptions::new()).expect("valid annotations");
        let rendered = definitions[0].trait_code().to_string();

        assert!(rendered.contains("Fetches a single item by name."), "{rendered}");
        assert!(rendered.contains("A second line of documentation."), "{rendered}");
        assert_eq!(rendered.matches("[doc").count(), 2, "{rendered}");
    }

    #[cfg_attr(miri, ignore)] // proto compilation and filesystem I/O are unsupported under Miri.
    #[test]
    fn proto_service_leading_comment_documents_the_trait() {
        let descriptor = compile_descriptor(
            "service_docs",
            r#"
                syntax = "proto3";
                package docs;
                import "google/api/annotations.proto";
                message Req { string name = 1; }
                message Resp { string value = 1; }
                // Manages the shelves in the library.
                service Library {
                  rpc Get(Req) returns (Resp) { option (google.api.http) = { get: "/v1/items/{name}" }; }
                }
                service Undocumented {
                  rpc Get(Req) returns (Resp) { option (google.api.http) = { get: "/v2/items/{name}" }; }
                }
            "#,
            true,
        );
        let definitions = definitions_from_descriptor(&descriptor, &DescriptorOptions::new()).expect("valid annotations");
        let library = definitions.iter().find(|d| d.trait_name() == "Library").expect("Library");
        let undocumented = definitions.iter().find(|d| d.trait_name() == "Undocumented").expect("Undocumented");

        let library_code = library.trait_code().to_string();
        assert!(library_code.contains("Manages the shelves in the library."), "{library_code}");
        assert_eq!(library_code.matches("[doc").count(), 1, "{library_code}");

        let undocumented_code = undocumented.trait_code().to_string();
        assert!(!undocumented_code.contains("[doc"), "{undocumented_code}");
    }

    #[cfg_attr(miri, ignore)] // proto compilation and filesystem I/O are unsupported under Miri.
    #[test]
    fn maps_type_paths() {
        assert_eq!(relative_type_path("library.GetShelfRequest", "library", &[]), "GetShelfRequest");
        assert_eq!(relative_type_path("a.b.c.Message", "a.b.c", &[]), "Message");
        assert_eq!(relative_type_path("NoPackage", "", &[]), "NoPackage");
    }

    #[cfg_attr(miri, ignore)] // proto compilation and filesystem I/O are unsupported under Miri.
    #[test]
    fn decode_error_is_reported() {
        let err = definitions_from_descriptor(b"not a descriptor set", &opts()).expect_err("invalid descriptor bytes");
        assert!(err.to_string().contains("decode"));
    }

    #[cfg_attr(miri, ignore)] // proto compilation and filesystem I/O are unsupported under Miri.
    #[test]
    fn reads_annotated_unary_services() {
        let services = definitions_from_descriptor(&valid_descriptor(), &opts()).expect("annotations are read");

        assert_eq!(services.len(), 1);
        assert_eq!(services[0].module_name(), "library");
        let code = services[0].generate(CodegenOptions::default()).to_string();
        assert!(code.contains("pub trait Library"));
        assert!(code.contains("get"));
        assert!(code.contains("post"));
        assert!(code.contains("put"));
        assert!(code.contains("delete"));
        assert!(code.contains("patch"));
        assert!(code.contains("custom"));
        assert!(code.contains("HEAD"));
        assert!(code.contains("Request"));
        assert!(code.contains("Response"));
        assert!(code.contains("RequestBodyKind :: Whole"));
        assert!(code.contains("RequestBodyKind :: Field"));
        assert!(code.contains("ResponseBodyKind :: Field"));
        assert!(!code.contains("no_annotation"));
    }

    #[cfg_attr(miri, ignore)] // proto compilation and filesystem I/O are unsupported under Miri.
    #[test]
    fn skips_services_when_http_extension_is_absent() {
        let descriptor = compile_descriptor(
            "no_http_extension",
            r#"
                syntax = "proto3";
                package library;

                message Request {}
                message Response {}

                service Library {
                  rpc Unannotated(Request) returns (Response);
                }
            "#,
            false,
        );

        let services = definitions_from_descriptor(&descriptor, &opts()).expect("descriptor is valid");

        assert!(services.is_empty());
    }

    #[cfg_attr(miri, ignore)] // proto compilation and filesystem I/O are unsupported under Miri.
    #[test]
    fn rejects_streaming_annotated_methods() {
        let descriptor = compile_descriptor(
            "streaming",
            r#"
                syntax = "proto3";
                package library;

                import "google/api/annotations.proto";

                message Request {}
                message Response {}

                service Library {
                  rpc Stream(stream Request) returns (Response) {
                    option (google.api.http) = {
                      get: "/v1/stream"
                    };
                  }
                }
            "#,
            true,
        );

        let err = definitions_from_descriptor(&descriptor, &opts()).expect_err("streaming is rejected");

        assert!(err.to_string().contains("streaming"));
        assert!(std::error::Error::source(&err).is_none());
    }

    #[cfg_attr(miri, ignore)] // proto compilation and filesystem I/O are unsupported under Miri.
    #[test]
    fn reports_rules_without_patterns() {
        let descriptor = compile_descriptor(
            "no_pattern",
            r#"
                syntax = "proto3";
                package library;

                import "google/api/annotations.proto";

                message Request {}
                message Response {}

                service Library {
                  rpc MissingPattern(Request) returns (Response) {
                    option (google.api.http) = {
                      body: "*"
                    };
                  }
                }
            "#,
            true,
        );

        let err = definitions_from_descriptor(&descriptor, &opts()).expect_err("pattern is required");

        assert!(err.to_string().contains("no URL pattern"));
        assert!(std::error::Error::source(&err).is_none());
    }

    #[cfg_attr(miri, ignore)] // proto compilation and filesystem I/O are unsupported under Miri.
    #[test]
    fn surfaces_invalid_path_template() {
        let descriptor = compile_descriptor(
            "invalid_template",
            r#"
                syntax = "proto3";
                package library;

                import "google/api/annotations.proto";

                message Request {}
                message Response {}

                service Library {
                  rpc BadTemplate(Request) returns (Response) {
                    option (google.api.http) = {
                      get: "no-leading-slash"
                    };
                  }
                }
            "#,
            true,
        );

        let err = definitions_from_descriptor(&descriptor, &opts()).expect_err("bad template is rejected");

        assert!(err.to_string().contains("invalid path template"));
        assert!(std::error::Error::source(&err).is_some());
    }

    #[cfg_attr(miri, ignore)] // proto compilation and filesystem I/O are unsupported under Miri.
    #[test]
    fn malformed_extension_values_are_reported() {
        let descriptor = compile_descriptor(
            "malformed_extension",
            r#"
                syntax = "proto2";
                package malformed;

                import "google/protobuf/descriptor.proto";

                extend google.protobuf.MethodOptions {
                  optional string scalar_http = 50001;
                }
            "#,
            false,
        );
        let pool = DescriptorPool::decode(descriptor.as_slice()).expect("descriptor pool decodes");
        let options_desc = pool
            .get_message_by_name("google.protobuf.MethodOptions")
            .expect("method options descriptor is present");
        let scalar_ext = pool
            .get_extension_by_name("malformed.scalar_http")
            .expect("scalar extension is present");
        let mut options = DynamicMessage::new(options_desc);
        options.set_extension(&scalar_ext, Value::String("not a message".into()));

        let msg = pool
            .get_message_by_name("google.protobuf.MethodOptions")
            .expect("method options descriptor is present");
        let err = read_http_rule("Malformed", &options, Some(&scalar_ext), &msg, &msg).expect_err("non-message extension is malformed");

        assert!(err.to_string().contains("malformed http annotation"));
    }

    #[cfg_attr(miri, ignore)] // proto compilation and filesystem I/O are unsupported under Miri.
    #[test]
    fn extensions_without_additional_bindings_field_are_supported() {
        let descriptor = compile_descriptor(
            "fake_http_extension",
            r#"
                syntax = "proto2";
                package fake;

                import "google/protobuf/descriptor.proto";

                message FakeHttp {
                  optional string get = 1;
                }

                extend google.protobuf.MethodOptions {
                  optional FakeHttp fake_http = 50002;
                }
            "#,
            false,
        );
        let pool = DescriptorPool::decode(descriptor.as_slice()).expect("descriptor pool decodes");
        let options_desc = pool
            .get_message_by_name("google.protobuf.MethodOptions")
            .expect("method options descriptor is present");
        let fake_desc = pool.get_message_by_name("fake.FakeHttp").expect("fake http descriptor is present");
        let fake_ext = pool.get_extension_by_name("fake.fake_http").expect("fake extension is present");
        let mut fake_http = DynamicMessage::new(fake_desc.clone());
        fake_http.set_field_by_name("get", Value::String("/v1/fake".into()));
        let mut options = DynamicMessage::new(options_desc);
        options.set_extension(&fake_ext, Value::Message(fake_http));

        let rule = read_http_rule("Fake", &options, Some(&fake_ext), &fake_desc, &fake_desc)
            .expect("fake annotation is valid")
            .expect("fake annotation exists");
        let routes = rule.lower();

        assert_eq!(routes.len(), 1);
    }

    #[cfg_attr(miri, ignore)] // proto compilation and filesystem I/O are unsupported under Miri.
    #[test]
    fn malformed_http_message_fields_are_reported() {
        let descriptor = compile_descriptor(
            "malformed_http_fields",
            r#"
                syntax = "proto2";
                package malformed_fields;

                import "google/protobuf/descriptor.proto";

                message BadGet {
                  optional int32 get = 1;
                }

                message BadCustom {
                  optional string custom = 1;
                }

                message BadAdditional {
                  optional string get = 1;
                  repeated string additional_bindings = 2;
                }

                message CustomPattern {
                  optional string kind = 1;
                  optional string path = 2;
                }

                message CustomRule {
                  optional CustomPattern custom = 1;
                }

                extend google.protobuf.MethodOptions {
                  optional BadGet bad_get = 50003;
                  optional BadCustom bad_custom = 50004;
                  optional BadAdditional bad_additional = 50005;
                  optional CustomRule custom_rule = 50006;
                }
            "#,
            false,
        );
        let pool = DescriptorPool::decode(descriptor.as_slice()).expect("descriptor pool decodes");
        let options_desc = pool
            .get_message_by_name("google.protobuf.MethodOptions")
            .expect("method options descriptor is present");
        let msg = options_desc.clone();

        let bad_get_ext = pool
            .get_extension_by_name("malformed_fields.bad_get")
            .expect("bad_get extension is present");
        let mut bad_get = DynamicMessage::new(
            pool.get_message_by_name("malformed_fields.BadGet")
                .expect("BadGet descriptor is present"),
        );
        bad_get.set_field_by_name("get", Value::I32(1));
        let mut bad_get_options = DynamicMessage::new(options_desc.clone());
        bad_get_options.set_extension(&bad_get_ext, Value::Message(bad_get));
        let err = read_http_rule("BadGet", &bad_get_options, Some(&bad_get_ext), &msg, &msg).expect_err("pattern type is rejected");
        assert!(err.to_string().contains("pattern is not a string"));

        let bad_custom_ext = pool
            .get_extension_by_name("malformed_fields.bad_custom")
            .expect("bad_custom extension is present");
        let mut bad_custom = DynamicMessage::new(
            pool.get_message_by_name("malformed_fields.BadCustom")
                .expect("BadCustom descriptor is present"),
        );
        bad_custom.set_field_by_name("custom", Value::String("not a message".into()));
        let mut bad_custom_options = DynamicMessage::new(options_desc.clone());
        bad_custom_options.set_extension(&bad_custom_ext, Value::Message(bad_custom));
        let err = read_http_rule("BadCustom", &bad_custom_options, Some(&bad_custom_ext), &msg, &msg)
            .expect_err("custom pattern type is rejected");
        assert!(err.to_string().contains("custom pattern is not a message"));

        let custom_ext = pool.get_extension_by_name("malformed_fields.custom_rule").unwrap();
        for (present, value, expected) in [
            (
                "path",
                "/v1/custom",
                "RPC `Custom` has a malformed http annotation: custom pattern has no kind",
            ),
            (
                "kind",
                "REPORT",
                "RPC `Custom` has a malformed http annotation: custom pattern has no path",
            ),
        ] {
            let mut custom = DynamicMessage::new(pool.get_message_by_name("malformed_fields.CustomPattern").unwrap());
            custom.set_field_by_name(present, Value::String(value.into()));
            let mut rule = DynamicMessage::new(pool.get_message_by_name("malformed_fields.CustomRule").unwrap());
            rule.set_field_by_name("custom", Value::Message(custom));
            let mut options = DynamicMessage::new(options_desc.clone());
            options.set_extension(&custom_ext, Value::Message(rule));

            let error = read_http_rule("Custom", &options, Some(&custom_ext), &msg, &msg).unwrap_err();
            assert!(error.is_malformed());
            assert_eq!(error.to_string(), expected);
        }

        let bad_additional_ext = pool
            .get_extension_by_name("malformed_fields.bad_additional")
            .expect("bad_additional extension is present");
        let mut bad_additional = DynamicMessage::new(
            pool.get_message_by_name("malformed_fields.BadAdditional")
                .expect("BadAdditional descriptor is present"),
        );
        bad_additional.set_field_by_name("get", Value::String("/v1/bad".into()));
        bad_additional.set_field_by_name("additional_bindings", Value::List(vec![Value::String("bad".into())]));
        let mut bad_additional_options = DynamicMessage::new(options_desc);
        bad_additional_options.set_extension(&bad_additional_ext, Value::Message(bad_additional));
        let err = read_http_rule("BadAdditional", &bad_additional_options, Some(&bad_additional_ext), &msg, &msg)
            .expect_err("additional binding type is rejected");
        assert!(err.to_string().contains("additional_binding is not a message"));
    }

    #[cfg_attr(miri, ignore)] // proto compilation and filesystem I/O are unsupported under Miri.
    #[test]
    fn field_helpers_distinguish_absent_empty_and_non_string_values() {
        let descriptor = valid_descriptor();
        let pool = DescriptorPool::decode(descriptor.as_slice()).expect("descriptor pool decodes");
        let http_ext = pool.get_extension_by_name("google.api.http").expect("http extension is present");
        let service = pool.get_service_by_name("library.Library").expect("service is present");

        let get = service
            .methods()
            .find(|method| method.name() == "Get")
            .expect("GET method is present");
        let get_options = get.options();
        let get_rule = read_http_rule(get.name(), &get_options, Some(&http_ext), &get.input(), &get.output())
            .expect("GET annotation is valid")
            .expect("GET annotation exists");
        let get_routes = get_rule.lower();
        assert_eq!(get_routes.len(), 2);
        assert_eq!(get_routes[0].body(), &RequestBody::None);
        assert_eq!(get_routes[0].response_body(), &ResponseBody::Field("item".into()));

        let post = service
            .methods()
            .find(|method| method.name() == "Post")
            .expect("POST method is present");
        let post_options = post.options();
        let post_rule = read_http_rule(post.name(), &post_options, Some(&http_ext), &post.input(), &post.output())
            .expect("POST annotation is valid")
            .expect("POST annotation exists");
        let post_routes = post_rule.lower();
        assert_eq!(post_routes[0].body(), &RequestBody::Whole);
        assert_eq!(post_routes[0].response_body(), &ResponseBody::Whole);

        let custom = service
            .methods()
            .find(|method| method.name() == "Custom")
            .expect("custom method is present");
        let custom_options = custom.options();
        let custom_value = custom_options.get_extension(&http_ext);
        let custom_message = custom_value.as_message().expect("custom annotation is a message");
        assert_eq!(field_str(custom_message, "custom"), None);
    }

    #[cfg_attr(miri, ignore)] // proto compilation and filesystem I/O are unsupported under Miri.
    #[test]
    fn from_fds_produces_service_code() {
        let descriptor = compile_descriptor(
            "oneshot",
            r#"
                syntax = "proto3";
                package oneshot;
                import "google/api/annotations.proto";
                message GetReq { string name = 1; }
                message GetResp { string value = 1; }
                service OneShot {
                    rpc Get(GetReq) returns (GetResp) {
                        option (google.api.http) = { get: "/v1/{name}" };
                    }
                }
            "#,
            true,
        );

        let code = generated(&descriptor, &opts());

        assert!(code.contains("pub trait OneShot"));
        assert!(code.contains("fn try_transcode"));
        assert!(code.contains("GetReq"));

        let definitions = definitions_from_descriptor(&descriptor, &opts()).expect("decodes");
        assert_eq!(definitions.len(), 1);
        assert_eq!(definitions[0].module_name(), "oneshot");
    }

    #[cfg_attr(miri, ignore)] // proto compilation and filesystem I/O are unsupported under Miri.
    #[test]
    fn from_fds_classifies_an_enum_path_variable() {
        let descriptor = compile_descriptor(
            "enumpath",
            r#"
                syntax = "proto3";
                package enumpath;
                import "google/api/annotations.proto";
                enum State { STATE_UNSPECIFIED = 0; ACTIVE = 1; }
                message Req { State state = 1; }
                message Resp { string value = 1; }
                service Svc {
                    rpc Get(Req) returns (Resp) {
                        option (google.api.http) = { get: "/v1/state/{state}" };
                    }
                }
            "#,
            true,
        );

        let code = generated(&descriptor, &opts());
        assert!(code.contains("parse_path_enum_value"), "{code}");
        assert!(
            code.contains("State :: from_str_name") || code.contains("State::from_str_name"),
            "{code}"
        );
    }

    #[cfg_attr(miri, ignore)] // proto compilation and filesystem I/O are unsupported under Miri.
    #[test]
    fn from_fds_classifies_a_nested_enum_path_variable() {
        let descriptor = compile_descriptor(
            "nestedenum",
            r#"
                syntax = "proto3";
                package nestedenum;
                import "google/api/annotations.proto";
                enum Genre { GENRE_UNSPECIFIED = 0; SCIENCE = 1; }
                message Filters { Genre genre = 1; }
                message Req { Filters filters = 1; }
                message Resp { string value = 1; }
                service Svc {
                    rpc Get(Req) returns (Resp) {
                        option (google.api.http) = { get: "/v1/books/{filters.genre}" };
                    }
                }
            "#,
            true,
        );

        let code = generated(&descriptor, &opts());
        assert!(code.contains("parse_path_enum_value"), "{code}");
        assert!(
            code.contains("Genre :: from_str_name") || code.contains("Genre::from_str_name"),
            "{code}"
        );
    }

    #[cfg_attr(miri, ignore)] // proto compilation and filesystem I/O are unsupported under Miri.
    #[test]
    fn path_variable_cannot_descend_through_a_scalar() {
        let descriptor = compile_descriptor(
            "scalarpath",
            r#"
                syntax = "proto3";
                package scalarpath;
                import "google/api/annotations.proto";
                message Req { string a = 1; }
                message Resp { string value = 1; }
                service Svc {
                    rpc Get(Req) returns (Resp) {
                        option (google.api.http) = { get: "/v1/{a.b}" };
                    }
                }
            "#,
            true,
        );

        let error = definitions_from_descriptor(&descriptor, &opts()).expect_err("scalar-intermediate path is rejected");
        assert!(error.is_malformed());
        assert!(error.to_string().contains("descends through non-message field `a`"));
    }

    #[cfg_attr(miri, ignore)] // proto compilation and filesystem I/O are unsupported under Miri.
    #[test]
    fn path_variable_must_name_an_existing_field() {
        let descriptor = compile_descriptor(
            "missingpath",
            r#"
                syntax = "proto3";
                package missingpath;
                import "google/api/annotations.proto";
                message Req { string present = 1; }
                message Resp {}
                service Svc {
                    rpc Get(Req) returns (Resp) {
                        option (google.api.http) = { get: "/v1/{missing}" };
                    }
                }
            "#,
            true,
        );

        let error = definitions_from_descriptor(&descriptor, &opts()).expect_err("missing capture field is rejected");
        assert!(error.is_unknown_field());
        assert!(error.to_string().contains("path variable"));
        assert!(error.to_string().contains("missing"));
    }

    #[cfg_attr(miri, ignore)] // proto compilation and filesystem I/O are unsupported under Miri.
    #[test]
    fn path_variable_rejects_unsupported_leaf_shapes() {
        for (name, field, capture, expected) in [
            ("repeated", "repeated string values = 1;", "values", "repeated or map"),
            ("message", "Nested nested = 1;", "nested", "primitive or enum"),
            ("oneof", "oneof choice { string value = 1; }", "value", "oneof"),
        ] {
            let source = format!(
                r#"
                    syntax = "proto3";
                    package {name};
                    import "google/api/annotations.proto";
                    message Nested {{ string value = 1; }}
                    message Req {{ {field} }}
                    message Resp {{}}
                    service Svc {{
                        rpc Get(Req) returns (Resp) {{
                            option (google.api.http) = {{ get: "/v1/{{{capture}}}" }};
                        }}
                    }}
                "#
            );
            let descriptor = compile_descriptor(name, &source, true);
            let error = definitions_from_descriptor(&descriptor, &opts()).expect_err("unsupported capture shape is rejected");
            assert!(error.is_malformed());
            assert!(error.to_string().contains(expected), "{error}");
        }
    }

    #[cfg_attr(miri, ignore)] // proto compilation and filesystem I/O are unsupported under Miri.
    #[test]
    fn optional_primitive_path_variable_is_accepted() {
        let descriptor = compile_descriptor(
            "optionalpath",
            r#"
                syntax = "proto3";
                package optionalpath;
                import "google/api/annotations.proto";
                message Req { optional string value = 1; }
                message Resp {}
                service Svc {
                    rpc Get(Req) returns (Resp) {
                        option (google.api.http) = { get: "/v1/{value}" };
                    }
                }
            "#,
            true,
        );

        let definitions = definitions_from_descriptor(&descriptor, &opts()).expect("synthetic optional oneof is accepted");
        assert_eq!(definitions.len(), 1);
    }

    #[cfg_attr(miri, ignore)] // proto compilation and filesystem I/O are unsupported under Miri.
    #[test]
    fn prost_keyword_field_identifiers_match_generated_messages() {
        let descriptor = compile_descriptor(
            "keywordfields",
            r#"
                syntax = "proto3";
                package keywordfields;
                import "google/api/annotations.proto";
                message Req {
                    string self = 1;
                    string extern = 2;
                    string gen = 3;
                }
                message Resp {}
                service Svc {
                    rpc Get(Req) returns (Resp) {
                        option (google.api.http) = {
                            get: "/v1/{self}"
                            additional_bindings { get: "/v1/extern/{extern}" }
                            additional_bindings { get: "/v1/gen/{gen}" }
                        };
                    }
                }
            "#,
            true,
        );

        let code = generated(&descriptor, &opts());
        assert!(code.contains("request . self_") || code.contains("request.self_"), "{code}");
        assert!(code.contains("request . extern_") || code.contains("request.extern_"), "{code}");
        assert!(code.contains("request . r#gen") || code.contains("request.r#gen"), "{code}");
    }

    #[cfg_attr(miri, ignore)] // proto compilation and filesystem I/O are unsupported under Miri.
    #[test]
    fn response_body_default_json_covers_every_field_kind() {
        let descriptor = compile_descriptor(
            "defaultjson",
            r#"
                syntax = "proto3";
                package defaultjson;
                enum Color { RED = 0; GREEN = 1; }
                message Inner { string leaf = 1; }
                message All {
                    repeated string list_f = 1;
                    map<string, string> map_f = 2;
                    optional string opt_f = 3;
                    Inner msg_f = 4;
                    bool bool_f = 5;
                    string str_f = 6;
                    bytes bytes_f = 7;
                    int64 i64_f = 8;
                    uint64 u64_f = 9;
                    int32 i32_f = 10;
                    double dbl_f = 11;
                    Color enum_f = 12;
                }
            "#,
            false,
        );
        let pool = prost_reflect::DescriptorPool::decode(descriptor.as_slice()).expect("descriptor pool decodes");
        let message = pool.get_message_by_name("defaultjson.All").expect("All message exists");
        let default_of = |name: &str| {
            let field = message.get_field_by_name(name).expect("field exists");
            response_body_default_json(&field)
        };

        assert_eq!(default_of("list_f"), "[]");
        assert_eq!(default_of("map_f"), "{}");
        assert_eq!(default_of("opt_f"), "null");
        assert_eq!(default_of("msg_f"), "null");
        assert_eq!(default_of("bool_f"), "false");
        assert_eq!(default_of("str_f"), "\"\"");
        assert_eq!(default_of("bytes_f"), "\"\"");
        assert_eq!(default_of("i64_f"), "\"0\"");
        assert_eq!(default_of("u64_f"), "\"0\"");
        assert_eq!(default_of("i32_f"), "0");
        assert_eq!(default_of("dbl_f"), "0");
        assert_eq!(default_of("enum_f"), "\"RED\"");
    }

    #[cfg_attr(miri, ignore)] // proto compilation and filesystem I/O are unsupported under Miri.
    #[test]
    fn enum_field_rust_type_is_none_for_an_empty_field_path() {
        let descriptor = compile_descriptor(
            "emptypath",
            r#"
                syntax = "proto3";
                package emptypath;
                message Req { string a = 1; }
            "#,
            false,
        );
        let pool = prost_reflect::DescriptorPool::decode(descriptor.as_slice()).expect("descriptor pool decodes");
        let message = pool.get_message_by_name("emptypath.Req").expect("Req message exists");
        assert_eq!(enum_field_rust_type(&message, &[], "emptypath", &[]), None);
    }

    #[cfg_attr(miri, ignore)] // proto compilation and filesystem I/O are unsupported under Miri.
    #[test]
    fn enum_field_rust_type_is_none_for_non_enum_leaf_and_scalar_intermediate() {
        // These paths are guarded upstream by path-field validation, so the
        // defensive `None` arms are exercised directly here.
        let descriptor = compile_descriptor(
            "enumpath",
            r#"
                syntax = "proto3";
                package enumpath;
                message Inner { string leaf = 1; }
                message Req { string scalar = 1; Inner inner = 2; }
            "#,
            false,
        );
        let pool = prost_reflect::DescriptorPool::decode(descriptor.as_slice()).expect("descriptor pool decodes");
        let message = pool.get_message_by_name("enumpath.Req").expect("Req message exists");

        // Leaf field is a scalar, not an enum.
        assert_eq!(enum_field_rust_type(&message, &["scalar".to_owned()], "enumpath", &[]), None);
        // A non-leaf segment names a scalar, so the walk cannot descend.
        assert_eq!(
            enum_field_rust_type(&message, &["scalar".to_owned(), "leaf".to_owned()], "enumpath", &[]),
            None
        );
        // The leaf resolves through a message intermediate but is itself a scalar.
        assert_eq!(
            enum_field_rust_type(&message, &["inner".to_owned(), "leaf".to_owned()], "enumpath", &[]),
            None
        );
    }

    #[cfg_attr(miri, ignore)] // proto compilation and filesystem I/O are unsupported under Miri.
    #[test]
    fn compile_fds_writes_module_and_transcoder_files() {
        let descriptor = compile_descriptor(
            "compilefds",
            r#"
                syntax = "proto3";
                package compilefds;
                import "google/api/annotations.proto";
                message GetReq { string name = 1; }
                message GetResp { string value = 1; }
                service OneShot {
                    rpc Get(GetReq) returns (GetResp) {
                        option (google.api.http) = { get: "/v1/{name}" };
                    }
                }
            "#,
            true,
        );
        let out = scratch_dir("compilefds-out");
        compile_fds(&descriptor, &out).unwrap();
        let parse = |name| syn::parse_file(&fs::read_to_string(out.path().join(name)).unwrap()).unwrap();
        let service = parse("compilefds.rest.rs");
        let dispatcher = parse("transcoder.rest.rs");
        assert!(
            service
                .items
                .iter()
                .any(|item| matches!(item, syn::Item::Trait(t) if t.ident == "OneShot"))
        );
        assert!(
            dispatcher
                .items
                .iter()
                .any(|item| matches!(item, syn::Item::Struct(s) if s.ident == "Transcoder"))
        );
    }

    #[cfg_attr(miri, ignore)] // proto compilation and filesystem I/O are unsupported under Miri.
    #[test]
    fn compile_fds_propagates_a_descriptor_decode_error() {
        let out = scratch_dir("compilefds-bad");
        compile_fds(b"\xff\xff not a FileDescriptorSet", &out).expect_err("invalid descriptor bytes error");
    }

    #[cfg_attr(miri, ignore)] // proto compilation and filesystem I/O are unsupported under Miri.
    #[test]
    fn leading_comment_ignores_a_blank_comment() {
        let descriptor = compile_descriptor(
            "blankdoc",
            "syntax = \"proto3\";\npackage blankdoc;\nimport \"google/api/annotations.proto\";\nmessage R { string name = 1; }\n//\u{20}\nservice Blank {\n  rpc Get(R) returns (R) { option (google.api.http) = { get: \"/v1/{name}\" }; }\n}\n",
            true,
        );
        let code = generated(&descriptor, &opts());
        assert!(code.contains("trait Blank"), "{code}");
    }

    #[cfg(any(test, feature = "build-openapi"))]
    #[cfg_attr(miri, ignore)] // proto compilation and filesystem I/O are unsupported under Miri.
    #[test]
    fn write_merges_openapi_specs_for_services_sharing_a_module() {
        let descriptor = compile_descriptor(
            "multi",
            r#"
                syntax = "proto3";
                package multi;
                import "google/api/annotations.proto";
                message AReq { string a = 1; }
                message AResp { string va = 1; }
                message BReq { string b = 1; }
                message BResp { string vb = 1; }
                service Alpha {
                    rpc GetA(AReq) returns (AResp) {
                        option (google.api.http) = { get: "/v1/alpha/{a}" };
                    }
                }
                service Beta {
                    rpc GetB(BReq) returns (BResp) {
                        option (google.api.http) = { get: "/v1/beta/{b}" };
                    }
                }
            "#,
            true,
        );
        let definitions = ServiceDefinition::from_fds(&descriptor, &opts()).expect("decodes");
        let mut generator = Generator::builder()
            .emit_openapi_spec(Some(OpenApiInfo::new("Multi", "v1")))
            .build();
        generator.add_all(definitions);
        let out = scratch_dir("multi-out");
        generator.write(&out).expect("writes merged output");

        let spec = fs::read_to_string(out.path().join("multi.openapi.json")).unwrap();
        assert!(spec.contains("/v1/alpha/{a}"), "alpha path merged: {spec}");
        assert!(spec.contains("/v1/beta/{b}"), "beta path merged: {spec}");
    }

    #[cfg_attr(miri, ignore)] // proto compilation and filesystem I/O are unsupported under Miri.
    #[test]
    fn prefix_filters_services_by_package() {
        assert_eq!(
            definitions_from_descriptor(&valid_descriptor(), &opts().package(".library"))
                .expect("matches")
                .len(),
            1
        );
        assert!(
            definitions_from_descriptor(&valid_descriptor(), &opts().package(".other"))
                .expect("no match")
                .is_empty()
        );
    }

    #[cfg_attr(miri, ignore)] // proto compilation and filesystem I/O are unsupported under Miri.
    #[test]
    fn relative_type_path_is_package_relative() {
        assert_eq!(relative_type_path("library.Shelf", "library", &[]), "Shelf");
        assert_eq!(relative_type_path("library.Outer.Inner", "library", &[]), "outer::Inner");
        assert_eq!(relative_type_path("other.Thing", "library", &[]), "super::other::Thing");
        assert_eq!(relative_type_path("a.b.Deep", "a.b", &[]), "Deep");
    }

    #[cfg_attr(miri, ignore)] // proto compilation and filesystem I/O are unsupported under Miri.
    #[test]
    fn extern_path_overrides_type_resolution() {
        let externs = vec![
            (".google.protobuf.Empty".to_owned(), "::prost_types::Empty".to_owned()),
            (".google.protobuf".to_owned(), "::prost_types".to_owned()),
        ];
        assert_eq!(
            relative_type_path("google.protobuf.Empty", "library", &externs),
            "::prost_types::Empty"
        );
        assert_eq!(
            relative_type_path("google.protobuf.Timestamp", "library", &externs),
            "::prost_types::Timestamp"
        );
        assert_eq!(relative_type_path("library.Shelf", "library", &externs), "Shelf");
    }

    #[cfg_attr(miri, ignore)] // proto compilation and filesystem I/O are unsupported under Miri.
    #[test]
    fn extern_resolution_prefers_the_longest_matching_prefix() {
        let externs = vec![
            (".google".to_owned(), "::short".to_owned()),
            (".google.protobuf".to_owned(), "::long".to_owned()),
        ];
        assert_eq!(relative_type_path("google.protobuf.Empty", "library", &externs), "::long::Empty");

        let dup = vec![
            (".a.b".to_owned(), "::first".to_owned()),
            (".a.b".to_owned(), "::second".to_owned()),
        ];
        assert_eq!(relative_type_path("a.b.Thing", "library", &dup), "::first::Thing");
    }

    #[cfg_attr(miri, ignore)] // proto compilation and filesystem I/O are unsupported under Miri.
    #[test]
    fn extern_prefix_snake_cases_intermediate_module_segments() {
        let externs = vec![(".root".to_owned(), "::root".to_owned())];
        assert_eq!(relative_type_path("root.MyMod.Thing", "library", &externs), "::root::my_mod::Thing");
    }

    #[cfg_attr(miri, ignore)] // proto compilation and filesystem I/O are unsupported under Miri.
    #[test]
    fn every_http_method_is_emitted_with_its_verb() {
        let code = generated(&valid_descriptor(), &opts());
        for method in ["GET", "PUT", "POST", "DELETE", "PATCH", "HEAD"] {
            assert!(
                code.contains(&format!("\"{method}\"")),
                "generated router is missing a `{method}` route"
            );
        }
    }

    #[cfg_attr(miri, ignore)] // proto compilation and filesystem I/O are unsupported under Miri.
    #[test]
    fn server_streaming_generates_a_stream_method() {
        let descriptor = compile_descriptor(
            "server_streaming",
            r#"
                syntax = "proto3";
                package library;
                import "google/api/annotations.proto";
                message ListReq { string filter = 1; }
                message Shelf { string name = 1; }
                service Library {
                    rpc List(ListReq) returns (stream Shelf) {
                        option (google.api.http) = { get: "/v1/shelves" };
                    }
                }
            "#,
            true,
        );

        let code = generated(&descriptor, &opts());
        assert!(code.contains("rest_over_grpc :: handling :: ResponseStream"));
        assert!(code.contains("StreamingResponse :: encode"));
        assert!(code.contains("StreamEncoding :: from_accept"));
        assert!(code.contains("fn try_transcode"));
        assert!(!code.contains("try_transcode_streaming"));
        assert!(code.contains("rest_over_grpc :: transcoding :: TranscodeResponse"));
    }

    #[cfg_attr(miri, ignore)] // proto compilation and filesystem I/O are unsupported under Miri.
    #[test]
    fn send_bounds_emit_send_and_supertrait() {
        let code = render(&valid_descriptor(), &opts(), Generator::new());
        assert!(code.contains("Send + :: core :: marker :: Sync") || code.contains("Send + ::core::marker::Sync"));
        assert!(code.matches("marker :: Send").count() >= 2);
    }

    #[cfg_attr(miri, ignore)] // proto compilation and filesystem I/O are unsupported under Miri.
    #[test]
    fn tonic_generator_option_emits_the_bridge() {
        let bridged = render(&valid_descriptor(), &opts(), Generator::new());
        assert!(bridged.replace(' ', "").contains("library_server::Library"));

        let plain = render(&valid_descriptor(), &opts(), Generator::builder().emit_tonic_bridge(false).build());
        assert!(!plain.replace(' ', "").contains("library_server::Library"));
    }
}
