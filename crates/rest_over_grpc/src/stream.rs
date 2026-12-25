// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Server-streaming response transcoding.
//!
//! A gRPC *server-streaming* RPC yields a sequence of response messages. There
//! is no single canonical way to render that sequence over HTTP/JSON, so this
//! module supports the three encodings the reference gateways offer, selected
//! by [`StreamEncoding`]:
//!
//! - [`StreamEncoding::JsonArray`] — the whole sequence as one JSON array
//!   (`[msg, msg, …]`), `application/json`.
//! - [`StreamEncoding::NdJson`] — newline-delimited JSON, one compact object per
//!   line, `application/x-ndjson` (also selected by the `application/jsonl`
//!   alias).
//! - [`StreamEncoding::Sse`] — [Server-Sent Events](https://developer.mozilla.org/docs/Web/API/Server-sent_events),
//!   one `data:` frame per message, `text/event-stream`.
//!
//! [`encode_frames`] adapts a stream of response messages into a stream of
//! encoded byte frames, so a streaming transport can forward each frame as it is
//! produced without buffering the whole response.
//!
//! Client-streaming and bidirectional RPCs cannot be transcoded to REST and are
//! rejected at code-generation time, so only the server-streaming direction is
//! modeled here.

use core::pin::Pin;

/// Re-export of [`futures_core::Stream`], so generated server-streaming service
/// traits can name the stream trait through `rest_over_grpc` without the
/// consumer taking a direct `futures-core` dependency.
pub use futures_core::Stream;
use futures_util::StreamExt as _;
use serde::Serialize;
use serde_json::to_writer;

use crate::handling::Status;
use crate::transcode::{ResponseBodyKind, TranscodeError, encode_response_into};

/// How a sequence of server-streamed response messages is rendered onto the
/// HTTP response body.
///
/// # Examples
///
/// ```
/// # fn main() {
/// # {
/// use rest_over_grpc::transcoding::StreamEncoding;
///
/// assert_eq!(StreamEncoding::JsonArray.content_type(), "application/json");
/// assert_eq!(
///     StreamEncoding::NdJson.content_type(),
///     "application/x-ndjson"
/// );
/// assert_eq!(StreamEncoding::Sse.content_type(), "text/event-stream");
/// # }
/// # }
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[non_exhaustive]
pub enum StreamEncoding {
    /// The whole sequence as a single JSON array (`[a, b, …]`); an empty stream
    /// renders as `[]`. Content type `application/json`.
    #[default]
    JsonArray,
    /// Newline-delimited JSON: each message is a compact JSON value followed by
    /// a `\n`. Content type `application/x-ndjson`.
    NdJson,
    /// [Server-Sent Events]: each message is emitted as a `data: <json>\n\n`
    /// frame. Content type `text/event-stream`.
    ///
    /// [Server-Sent Events]: https://developer.mozilla.org/docs/Web/API/Server-sent_events
    Sse,
}

impl StreamEncoding {
    /// The `Content-Type` header value for responses in this encoding.
    ///
    /// # Examples
    ///
    /// ```
    /// # fn main() {
    /// # {
    /// use rest_over_grpc::transcoding::StreamEncoding;
    ///
    /// assert_eq!(
    ///     StreamEncoding::NdJson.content_type(),
    ///     "application/x-ndjson"
    /// );
    /// # }
    /// # }
    /// ```
    #[must_use]
    pub const fn content_type(self) -> &'static str {
        match self {
            Self::JsonArray => "application/json",
            Self::NdJson => "application/x-ndjson",
            Self::Sse => "text/event-stream",
        }
    }

    /// Negotiates a streaming encoding from a request's `Accept` header.
    ///
    /// The acceptable supported media type with the highest quality value wins:
    /// `text/event-stream` selects [`Sse`](Self::Sse),
    /// `application/x-ndjson` (or `application/jsonl`) selects
    /// [`NdJson`](Self::NdJson), and `application/json` selects
    /// [`JsonArray`](Self::JsonArray). Unsupported media types and entries with
    /// `q=0` are ignored. Ties retain header order; an absent or wholly
    /// unsupported header falls back to JSON.
    ///
    /// # Examples
    ///
    /// ```
    /// # fn main() {
    /// # {
    /// use rest_over_grpc::transcoding::StreamEncoding;
    ///
    /// assert_eq!(
    ///     StreamEncoding::from_accept("text/event-stream"),
    ///     StreamEncoding::Sse
    /// );
    /// assert_eq!(
    ///     StreamEncoding::from_accept("application/x-ndjson"),
    ///     StreamEncoding::NdJson
    /// );
    /// assert_eq!(
    ///     StreamEncoding::from_accept("application/json"),
    ///     StreamEncoding::JsonArray
    /// );
    /// assert_eq!(StreamEncoding::from_accept(""), StreamEncoding::JsonArray);
    /// # }
    /// # }
    /// ```
    #[must_use]
    pub fn from_accept(accept: impl AsRef<str>) -> Self {
        Self::from_accept_values([accept])
    }

    /// Negotiates a streaming encoding across all values of an `Accept` header.
    ///
    /// Each header value may contain comma-separated media ranges. The supported
    /// range with the highest quality wins; ties retain their order across
    /// values. With no acceptable supported range, JSON is selected.
    ///
    /// # Examples
    ///
    /// ```
    /// use rest_over_grpc::transcoding::StreamEncoding;
    ///
    /// let values = vec![
    ///     String::from("application/json;q=0.1"),
    ///     String::from("text/event-stream;q=1"),
    /// ];
    /// assert_eq!(
    ///     StreamEncoding::from_accept_values(&values),
    ///     StreamEncoding::Sse
    /// );
    /// assert_eq!(
    ///     StreamEncoding::from_accept_values(std::iter::empty::<&str>()),
    ///     StreamEncoding::JsonArray
    /// );
    /// ```
    #[must_use]
    pub fn from_accept_values(values: impl IntoIterator<Item: AsRef<str>>) -> Self {
        let mut selected = None;
        for value in values {
            for (encoding, quality) in value.as_ref().split(',').filter_map(Self::accept_range) {
                if selected.is_none_or(|(_, current)| quality > current) {
                    selected = Some((encoding, quality));
                }
            }
        }
        selected.map_or(Self::JsonArray, |(encoding, _)| encoding)
    }

    fn accept_range(media: &str) -> Option<(Self, u16)> {
        let mut parts = media.split(';');
        let media_type = parts
            .next()
            .expect("split always yields the initial segment, even for empty input")
            .trim();
        let encoding = if media_type.eq_ignore_ascii_case("text/event-stream") {
            Self::Sse
        // #[gamma::skip(collection.reverse_array, reason = "The any predicate has no side effects and both candidates select the same encoding")]
        } else if ["application/x-ndjson", "application/jsonl"]
            .iter()
            .any(|candidate| media_type.eq_ignore_ascii_case(candidate))
        {
            Self::NdJson
        // #[gamma::skip(collection.reverse_array, reason = "The any predicate has no side effects and every candidate selects the same encoding")]
        } else if ["application/json", "*/*", "application/*"]
            .iter()
            .any(|candidate| media_type.eq_ignore_ascii_case(candidate))
        {
            Self::JsonArray
        } else {
            return None;
        };
        Some((encoding, accept_quality(parts)?))
    }
}

fn accept_quality<'a>(parameters: impl Iterator<Item = &'a str>) -> Option<u16> {
    let mut quality = None;
    for parameter in parameters {
        let parameter = parameter.trim();
        let Some((name, value)) = parameter.split_once('=') else {
            if parameter.eq_ignore_ascii_case("q") {
                return None;
            }
            continue;
        };
        if !name.trim().eq_ignore_ascii_case("q") {
            continue;
        }
        if quality.is_some() {
            return None;
        }
        quality = Some(parse_quality(value.trim())?);
    }

    let quality = quality.unwrap_or(1_000);
    (quality > 0).then_some(quality)
}

fn parse_quality(value: &str) -> Option<u16> {
    let (integer, fraction) = value.split_once('.').unwrap_or((value, ""));
    if fraction.len() > 3 || !fraction.bytes().all(|digit| digit.is_ascii_digit()) {
        return None;
    }
    match integer {
        "0" => {
            let fraction = if fraction.is_empty() {
                0
            } else {
                // #[gamma::skip(try.propagate_to_unwrap, reason = "The preceding checks require one to three ASCII digits, guaranteeing u16 parsing and u32 length conversion")]
                fraction.parse::<u16>().ok()? * 10_u16.pow(3 - u32::try_from(fraction.len()).ok()?)
            };
            Some(fraction)
        }
        "1" if fraction.bytes().all(|digit| digit == b'0') => Some(1_000),
        _ => None,
    }
}

#[test]
fn quality_parser_rejects_malformed_before_negotiation() {
    for value in ["2", "0.x", "0.+5", "0.0001", "1.001", "-1"] {
        assert_eq!(parse_quality(value), None, "{value}");
    }
    for (value, expected) in [("0", 0), ("0.001", 1), ("0.999", 999), ("1.000", 1000)] {
        assert_eq!(parse_quality(value), Some(expected), "{value}");
    }
}

/// Serializes one message with its streaming envelope.
fn serialize_framed_item<T: Serialize>(
    encoding: StreamEncoding,
    first: bool,
    message: &T,
    response_body: ResponseBodyKind,
    capacity_hint: usize,
) -> Result<Vec<u8>, Status> {
    let mut frame = Vec::with_capacity(capacity_hint);
    match encoding {
        StreamEncoding::JsonArray => frame.push(if first { b'[' } else { b',' }),
        StreamEncoding::NdJson => {}
        StreamEncoding::Sse => frame.extend_from_slice(b"data: "),
    }
    match response_body {
        ResponseBodyKind::Whole => {
            to_writer(&mut frame, message).map_err(|error| Status::internal(format!("failed to serialize a streamed message: {error}")))?;
        }
        ResponseBodyKind::Field { .. } => {
            encode_response_into(message, response_body, &mut frame).map_err(TranscodeError::into_status)?;
        }
    }
    match encoding {
        StreamEncoding::JsonArray => {}
        StreamEncoding::NdJson => frame.push(b'\n'),
        StreamEncoding::Sse => frame.extend_from_slice(b"\n\n"),
    }
    Ok(frame)
}

/// The driver state threaded through [`encode_frames`]'s unfold.
struct FrameState<S> {
    stream: Pin<Box<S>>,
    encoding: StreamEncoding,
    /// Whether the next item starts a JSON array.
    first: bool,
    /// Set once the terminal frame has been emitted so the stream fuses.
    done: bool,
    capacity_hint: usize,
}

// A 128-byte JSON item plus the longest framing (`data: ` and two newlines)
// fits without growing the buffer. Smaller items trade unused space for that headroom.
const MIN_FRAME_CAPACITY: usize = 136;
const MAX_FRAME_CAPACITY: usize = 65_536;

/// Adapts a stream of server-streamed response messages into a stream of encoded
/// byte frames in the chosen [`StreamEncoding`].
///
/// Framing (JSON-array brackets and separators, NDJSON newlines, SSE `data:`
/// envelopes) is applied incrementally, so a streaming transport can forward
/// each yielded frame immediately. Buffer reservations adapt to the previous
/// message size, capped at 64 KiB so an unusually large frame does not inflate
/// later small frames.
///
/// An input error is forwarded as the final item. JSON arrays remain incomplete
/// so the transport cannot mistake a truncated response for valid JSON.
///
/// # Examples
///
/// ```
/// # fn main() {
/// # {
/// use futures::StreamExt as _;
/// use futures_util::stream;
/// use rest_over_grpc::codegen_helpers::{StreamEncoding, encode_frames};
/// use rest_over_grpc::handling::Status;
/// use serde::Serialize;
///
/// #[derive(Debug, Serialize)]
/// struct Message {
///     n: u32,
/// }
///
/// let items = stream::iter(vec![
///     Ok::<_, Status>(Message { n: 1 }),
///     Ok(Message { n: 2 }),
/// ]);
/// let frames: Vec<Vec<u8>> = futures::executor::block_on(
///     encode_frames(items, StreamEncoding::JsonArray)
///         .map(|frame| frame.expect("frame"))
///         .collect(),
/// );
///
/// assert_eq!(
///     String::from_utf8(frames.concat()).expect("utf8"),
///     r#"[{"n":1},{"n":2}]"#
/// );
/// # }
/// # }
/// ```
pub fn encode_frames<S, T>(items: S, encoding: StreamEncoding) -> impl Stream<Item = Result<Vec<u8>, Status>>
where
    S: Stream<Item = Result<T, Status>>,
    T: Serialize,
{
    encode_frames_response(items, encoding, ResponseBodyKind::Whole)
}

pub(crate) fn encode_frames_response<S, T>(
    items: S,
    encoding: StreamEncoding,
    response_body: ResponseBodyKind,
) -> impl Stream<Item = Result<Vec<u8>, Status>>
where
    S: Stream<Item = Result<T, Status>>,
    T: Serialize,
{
    let state = FrameState {
        stream: Box::pin(items),
        encoding,
        first: true,
        done: false,
        capacity_hint: MIN_FRAME_CAPACITY,
    };

    futures_util::stream::unfold(state, move |mut state| async move {
        if
        // #[gamma::skip(cond.always_false, tag = "outofmem", reason = "November 4 campaign: this mutation exceeded the memory limit")]
        state.done {
            return None;
        }

        match state.stream.next().await {
            Some(Ok(message)) => {
                let frame = match serialize_framed_item(state.encoding, state.first, &message, response_body, state.capacity_hint) {
                    Ok(frame) => frame,
                    Err(status) => {
                        state.done = true;
                        return Some((Err(status), state));
                    }
                };
                // Adapt to ordinary steady-state sizes, but avoid reserving a
                // huge next frame after a rare oversized message.
                state.capacity_hint = frame.len().clamp(MIN_FRAME_CAPACITY, MAX_FRAME_CAPACITY);
                state.first = false;
                Some((Ok(frame), state))
            }
            Some(Err(status)) => {
                state.done = true;
                Some((Err(status), state))
            }
            None => {
                // #[gamma::skip(stmt.delete_assign, tag = "outofmem", reason = "November 4 campaign: this mutation exceeded the memory limit")]
                state.done =
                // #[gamma::skip(literal.bool_flip, tag = "outofmem", reason = "November 4 campaign: this mutation exceeded the memory limit")]
                true;
                match state.encoding {
                    StreamEncoding::JsonArray => {
                        let closing = if state.first { b"[]".to_vec() } else { b"]".to_vec() };
                        Some((Ok(closing), state))
                    }
                    StreamEncoding::NdJson | StreamEncoding::Sse => None,
                }
            }
        }
    })
}

/// Maps a server-streaming response stream's foreign error type to [`Status`],
/// leaving the item type untouched.
///
/// Backs the `tonic` bridge for server-streaming RPCs: it converts each streamed
/// item's foreign error `E` (e.g. `tonic::Status`) to a [`Status`] via
/// `convert_status`, so this crate never names the foreign type.
///
/// # Examples
///
/// ```
/// # fn main() {
/// # {
/// use futures::StreamExt as _;
/// use futures_util::stream;
/// use rest_over_grpc::codegen_helpers::map_stream_status;
/// use rest_over_grpc::handling::{Code, Status};
///
/// // Stand in for a response stream whose items carry a foreign error type
/// // (here, a plain `&str`).
/// let source = stream::iter(vec![Ok::<u32, &str>(1), Err("boom")]);
/// let convert = |error: &str| Status::new(Code::Internal, error);
///
/// let items: Vec<_> = futures::executor::block_on(map_stream_status(source, convert).collect());
/// assert_eq!(items[0].as_ref().unwrap(), &1);
/// assert_eq!(items[1].as_ref().unwrap_err().code(), Code::Internal);
/// # }
/// # }
/// ```
#[doc(hidden)]
pub fn map_stream_status<S, T, E, C>(stream: S, convert_status: C) -> impl Stream<Item = Result<T, Status>> + Send
where
    S: Stream<Item = Result<T, E>> + Send,
    C: Fn(E) -> Status + Send,
    T: Send,
    E: Send,
{
    stream.map(move |item| item.map_err(&convert_status))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handling::Code;

    /// A message whose serialization always fails, to exercise the streamed
    /// item-serialization error path.
    struct Unserializable;

    impl Serialize for Unserializable {
        fn serialize<S: serde::Serializer>(&self, _serializer: S) -> Result<S::Ok, S::Error> {
            Err(serde::ser::Error::custom("intentional serialize failure"))
        }
    }

    #[test]
    fn encode_frames_forwards_a_streamed_item_serialization_failure() {
        let items = futures_util::stream::iter(vec![Ok::<_, Status>(Unserializable)]);
        let frames: Vec<_> = futures::executor::block_on(encode_frames(items, StreamEncoding::JsonArray).collect());
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].as_ref().expect_err("serialize fails").code(), Code::Internal);
    }

    #[test]
    fn encode_frames_wraps_each_item_in_its_sse_envelope() {
        #[derive(serde::Serialize)]
        struct Tick {
            n: u32,
        }

        let items = futures_util::stream::iter(vec![Ok::<_, Status>(Tick { n: 1 }), Ok(Tick { n: 2 })]);
        let frames: Vec<_> = futures::executor::block_on(encode_frames(items, StreamEncoding::Sse).collect());
        let frames: Vec<Vec<u8>> = frames.into_iter().map(|f| f.expect("frame encodes")).collect();
        assert_eq!(frames[0], b"data: {\"n\":1}\n\n");
        assert_eq!(frames[1], b"data: {\"n\":2}\n\n");
    }

    #[test]
    fn encode_frames_selects_a_response_body_field() {
        #[derive(serde::Serialize)]
        struct Tick {
            n: u32,
            ignored: u32,
        }

        let items = futures_util::stream::iter(vec![Ok::<_, Status>(Tick { n: 1, ignored: 9 })]);
        let frames: Vec<_> = futures::executor::block_on(
            encode_frames_response(
                items,
                StreamEncoding::JsonArray,
                ResponseBodyKind::Field {
                    name: "n",
                    default: "null",
                },
            )
            .collect(),
        );
        let body: Vec<u8> = frames.into_iter().flat_map(|frame| frame.expect("frame")).collect();
        assert_eq!(body, b"[1]");
    }

    #[test]
    fn from_accept_is_case_insensitive() {
        assert_eq!(StreamEncoding::from_accept("Text/Event-Stream"), StreamEncoding::Sse);
        assert_eq!(StreamEncoding::from_accept("APPLICATION/X-NDJSON"), StreamEncoding::NdJson);
        assert_eq!(StreamEncoding::from_accept("Application/JSONL"), StreamEncoding::NdJson);
        assert_eq!(
            StreamEncoding::from_accept("text/plain, Text/Event-Stream;q=0.9"),
            StreamEncoding::Sse
        );
    }

    #[test]
    fn from_accept_honors_quality_values() {
        assert_eq!(StreamEncoding::from_accept("text/event-stream;q=0"), StreamEncoding::JsonArray);
        assert_eq!(StreamEncoding::from_accept("text/event-stream;q=1.1"), StreamEncoding::JsonArray);
        assert_eq!(
            StreamEncoding::from_accept("text/event-stream;q=0, application/x-ndjson;q=0.5"),
            StreamEncoding::NdJson
        );
        assert_eq!(
            StreamEncoding::from_accept("text/event-stream;q=0.2, application/json;q=0.9"),
            StreamEncoding::JsonArray
        );
        assert_eq!(
            StreamEncoding::from_accept("application/x-ndjson;q=0.8, text/event-stream;q=0.8"),
            StreamEncoding::NdJson
        );
        for invalid in ["invalid", "", "NaN", "inf", "-0.1", "1.1", "+0.5", "1e-1", "0.1234"] {
            let accept = format!("text/event-stream;q={invalid}, application/x-ndjson;q=0.5");
            assert_eq!(StreamEncoding::from_accept(&accept), StreamEncoding::NdJson, "{accept}");
        }
        assert_eq!(
            StreamEncoding::from_accept("text/event-stream;q, application/x-ndjson;q=0.5"),
            StreamEncoding::NdJson
        );
        // A bare parameter that is not `q` is ignored, leaving the default quality.
        assert_eq!(StreamEncoding::from_accept("text/event-stream;charset"), StreamEncoding::Sse);
        assert_eq!(
            StreamEncoding::from_accept("text/event-stream;q=0.9;q=0.8, application/x-ndjson;q=0.5"),
            StreamEncoding::NdJson
        );
        for (quality, expected) in [
            ("0.", Some(0)),
            ("0.001", Some(1)),
            ("0.5", Some(500)),
            ("1.", Some(1_000)),
            ("1.000", Some(1_000)),
        ] {
            assert_eq!(parse_quality(quality), expected, "{quality}");
        }
    }

    #[test]
    fn from_accept_values_honors_quality_and_order_across_header_lines() {
        assert_eq!(
            StreamEncoding::from_accept_values(["application/json;q=0.1", "text/event-stream;q=1"]),
            StreamEncoding::Sse
        );
        assert_eq!(
            StreamEncoding::from_accept_values(["text/event-stream;q=0", "application/jsonl;q=0.5"]),
            StreamEncoding::NdJson
        );
        assert_eq!(
            StreamEncoding::from_accept_values(["application/jsonl;q=0.8", "text/event-stream;q=0.8"]),
            StreamEncoding::NdJson
        );
        assert_eq!(
            StreamEncoding::from_accept_values(["text/plain, application/json;q=0.1", "text/event-stream;q=0.9"]),
            StreamEncoding::Sse
        );
    }

    #[test]
    fn from_accept_values_falls_back_to_json() {
        assert_eq!(
            StreamEncoding::from_accept_values(["text/plain", "application/jsonl;q=0"]),
            StreamEncoding::JsonArray
        );
        assert_eq!(
            StreamEncoding::from_accept_values(std::iter::empty::<&str>()),
            StreamEncoding::JsonArray
        );
    }

    #[test]
    fn from_accept_recognizes_each_ndjson_media_type() {
        for media_type in ["application/x-ndjson", "application/jsonl"] {
            assert_eq!(StreamEncoding::from_accept(media_type), StreamEncoding::NdJson);
        }
    }
}
