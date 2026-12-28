// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Request decoding shared by manual and descriptor-based transcoders.

use serde::de::DeserializeOwned;
use serde::de::value::MapDeserializer;
use serde_json::from_slice;

use super::field_deserializer::FieldDeserializer;
use super::{RequestBodyKind, TranscodeError, overlay};
use crate::path::{MAX_QUERY_BYTES, MAX_QUERY_KEY_BYTES, MAX_QUERY_PAIRS};

/// Decodes an HTTP request body and query into a typed request message `T`.
///
/// The message JSON is assembled by layering the body (per `body_kind`) and then
/// the `query` parameters, and deserializing the result into `T`. Captured
/// **path** variables are *not* handled here — the generated transcoder pokes
/// them straight into `T`'s fields afterwards (see [`parse_path_field`](super::parse_path_field)), since
/// they take highest precedence.
///
/// When matching query and body keys, `foo_bar` and `fooBar` refer to the
/// same field. For manually defined requests, ensure that the names and
/// aliases of distinct fields in each message remain distinct after this
/// conversion. Use the same spelling in both sources for custom JSON names
/// that do not follow this convention.
///
/// Query-parameter values are percent-decoded before binding (treating `+` as a
/// space); body JSON is used as-is. Every call, including calls that supply raw
/// query pairs without [`QueryPairs::parse_limited`](crate::codegen_helpers::QueryPairs::parse_limited),
/// rejects more than 128 pairs, 4096 aggregate raw key bytes, or 16 KiB of
/// aggregate key/value bytes. The bounded raw-query parser also counts URI
/// separators against its 16 KiB limit.
///
/// # Errors
///
/// Returns a [`TranscodeError`] if the body is not valid JSON, if the assembled
/// value cannot form an object, if it fails to deserialize into `T`, or if the
/// query exceeds these limits. Exceeding a limit returns `Code::InvalidArgument`.
///
/// # Examples
///
/// ```
/// use rest_over_grpc::codegen_helpers::{RequestBodyKind, decode_request};
/// use serde::Deserialize;
///
/// #[derive(Debug, Deserialize)]
/// struct ListBooksRequest {
///     theme: String,
///     page_size: String,
/// }
///
/// let query = [("theme", "history"), ("page_size", "20")];
///
/// let request: ListBooksRequest = decode_request(&query, b"", RequestBodyKind::None)?;
/// assert_eq!(request.theme, "history");
/// assert_eq!(request.page_size, "20");
/// # Ok::<(), rest_over_grpc::codegen_helpers::TranscodeError>(())
/// ```
pub fn decode_request<T: DeserializeOwned>(query: &[(&str, &str)], body: &[u8], body_kind: RequestBodyKind) -> Result<T, TranscodeError> {
    decode(query, body, body_kind, None)
}

/// Decodes a request with generated lookups for nested fields and enum names.
///
/// Starting at message zero, `json_name` maps exact proto names to their JSON
/// names and leaves other keys unchanged. Serde receives query fields under
/// these JSON names, even when the query uses proto names. `child` returns
/// the next message ID and whether its keys are literal map keys, which
/// bypass name conversion.
///
/// `enum_number` receives the current message ID, the decoded field key and
/// the decoded query value. For an exact match to an enum name that looks
/// like a floating-point token, it returns `Some(number)` to override scalar
/// inference in `deserialize_any` only. `None` leaves ordinary inference in
/// place. `deserialize_str` and `deserialize_string` always receive the
/// original decoded text.
///
/// # Errors
///
/// Returns the same errors as [`decode_request`].
pub fn decode_request_with_fields<T: DeserializeOwned>(
    query: &[(&str, &str)],
    body: &[u8],
    body_kind: RequestBodyKind,
    json_name: fn(usize, &str) -> &str,
    child: fn(usize, &str) -> Option<(usize, bool)>,
    enum_number: fn(usize, &str, &str) -> Option<i32>,
) -> Result<T, TranscodeError> {
    decode(
        query,
        body,
        body_kind,
        Some(overlay::QueryLookup {
            json_name,
            child,
            enum_number,
        }),
    )
}

fn decode<T: DeserializeOwned>(
    query: &[(&str, &str)],
    body: &[u8],
    body_kind: RequestBodyKind,
    lookup: Option<overlay::QueryLookup>,
) -> Result<T, TranscodeError> {
    validate_query_budget(query)?;
    if let Some(result) = try_decode_fast(&body_kind, query, body) {
        return result;
    }

    if let Some(result) = overlay::try_decode_overlay(&body_kind, query, body, lookup) {
        return result;
    }

    debug_assert!(matches!(body_kind, RequestBodyKind::Field(_)) && query.is_empty() && body.is_empty());
    from_slice(b"{}").map_err(TranscodeError::deserialize)
}

fn validate_query_budget(query: &[(&str, &str)]) -> Result<(), TranscodeError> {
    if query.len() > MAX_QUERY_PAIRS {
        return Err(TranscodeError::structure(
            "query exceeds the parameter count or field-name size limit",
        ));
    }
    let mut key_bytes = 0usize;
    let mut total_bytes = 0usize;
    for &(key, value) in query {
        key_bytes = key_bytes.saturating_add(key.len());
        if key_bytes > MAX_QUERY_KEY_BYTES {
            return Err(TranscodeError::structure(
                "query exceeds the parameter count or field-name size limit",
            ));
        }
        total_bytes = total_bytes.saturating_add(key.len()).saturating_add(value.len());
        if total_bytes > MAX_QUERY_BYTES {
            return Err(TranscodeError::structure("query exceeds the request query size limit"));
        }
    }
    Ok(())
}

/// Deserializes directly when no body/query merge is needed.
fn try_decode_fast<T: DeserializeOwned>(
    body_kind: &RequestBodyKind,
    query: &[(&str, &str)],
    body: &[u8],
) -> Option<Result<T, TranscodeError>> {
    match body_kind {
        RequestBodyKind::None if query.is_empty() => {
            let pairs = query.iter().map(|(k, v)| (*k, *v));
            Some(T::deserialize(MapDeserializer::<_, serde::de::value::Error>::new(pairs)).map_err(TranscodeError::deserialize_value))
        }
        RequestBodyKind::Whole if query.is_empty() && !body.is_empty() => {
            Some(from_slice(body).map_err(TranscodeError::body_or_deserialize))
        }
        RequestBodyKind::Field(field) if query.is_empty() && !body.is_empty() => {
            Some(T::deserialize(FieldDeserializer::new(field, body)).map_err(TranscodeError::deserialize))
        }
        _ => None,
    }
}
