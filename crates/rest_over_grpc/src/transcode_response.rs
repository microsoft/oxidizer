// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Response value types produced by the transcode path.
//!
//! The generated transcode (`try_transcode` / `transcode`, emitted by
//! `rest_over_grpc::build`) yields a [`TranscodeResponse`]: a unary RPC is a
//! buffered [`HttpResponse`], while a server-streaming RPC becomes a
//! [`StreamingResponse`] whose encoded frames reach the wire incrementally rather
//! than being buffered first.
//!
//! These are the framework-neutral value types; a serving adapter
//! ([`serve_http`](https://docs.rs/rest_over_grpc/latest/rest_over_grpc/serving/fn.serve_http.html) /
//! [`RestService`](https://docs.rs/rest_over_grpc/latest/rest_over_grpc/serving/struct.RestService.html)) turns a
//! [`TranscodeResponse`] into an [`http::Response`] with a
//! [`http_body::Body`](https://docs.rs/http-body/latest/http_body/trait.Body.html) — buffered for a unary reply, streaming for a
//! server-streaming one.

use core::fmt;
use core::pin::Pin;
use core::task::{Context, Poll};

use futures_util::StreamExt as _;
#[cfg(any(test, feature = "serving", feature = "axum"))]
use http::header;
use http::{HeaderMap, HeaderValue};
use serde::Serialize;

use crate::context::{append_headers, strip_uncontrolled_response_headers};
use crate::handling::Status;
use crate::stream::{Stream, StreamEncoding, encode_frames, encode_frames_response};
use crate::transcode::ResponseBodyKind;
use crate::transcoding::HttpResponse;

/// A boxed stream of already-encoded response body frames.
///
/// Each item is one encoding frame (a JSON-array element, an NDJSON line, or an
/// SSE `data:` envelope); an [`Err`] terminates the stream with a [`Status`].
pub type FrameStream = Pin<Box<dyn Stream<Item = Result<Vec<u8>, Status>> + Send>>;

/// A boxed, `'static` stream of a server-streaming RPC's response messages.
///
/// This is the return type a server-streaming handler yields once initiation
/// succeeds: `async fn(&self, request, cx) -> Result<ResponseStream<T>, Status>`.
/// Boxing keeps the stream `'static` (independent of the `&self` / `Context`
/// borrows), so it can be forwarded to the wire by a streaming adapter after the
/// transcode call returns. Build one with [`Box::pin`].
///
/// # Examples
///
/// ```
/// # fn main() {
/// # {
/// use futures_util::stream;
/// use rest_over_grpc::handling::{ResponseStream, Status};
///
/// fn ticks() -> ResponseStream<u32> {
///     Box::pin(stream::iter(vec![Ok::<_, Status>(1), Ok(2)]))
/// }
/// # let _ = ticks();
/// # }
/// # }
/// ```
pub type ResponseStream<T> = Pin<Box<dyn Stream<Item = Result<T, Status>> + Send>>;

/// A server-streaming response whose body frames are produced incrementally.
///
/// A `StreamingResponse` forwards encoded frames as the handler produces them.
/// The HTTP status is always `200 OK`: the
/// response line and headers are sent before any handler item is observed, so a
/// mid-stream failure can only truncate the body (surfaced as a transport error
/// by the adapter), not change the status. A failure that happens *before*
/// streaming (for example, decoding the request) is reported on the unary path
/// as an [`HttpResponse`] instead.
///
/// # Examples
///
/// ```
/// # fn main() {
/// # {
/// use futures_util::stream;
/// use rest_over_grpc::handling::Status;
/// use rest_over_grpc::transcoding::{StreamEncoding, StreamingResponse};
/// use serde::Serialize;
///
/// #[derive(Serialize)]
/// struct Message {
///     n: u32,
/// }
///
/// let items = stream::iter(vec![Ok::<_, Status>(Message { n: 1 })]);
/// let response = StreamingResponse::encode(items, StreamEncoding::NdJson);
/// assert_eq!(response.content_type(), "application/x-ndjson");
/// # }
/// # }
/// ```
pub struct StreamingResponse {
    content_type: HeaderValue,
    headers: HeaderMap,
    frames: FrameStream,
}

pin_project_lite::pin_project! {
    struct RawFrames<S> {
        #[pin]
        source: Option<S>,
    }
}

impl<S: Stream<Item = Result<Vec<u8>, Status>>> Stream for RawFrames<S> {
    type Item = S::Item;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let mut source = self.project().source;
        let Some(stream) = source.as_mut().as_pin_mut() else {
            return Poll::Ready(None);
        };
        let frame = stream.poll_next(cx);
        if matches!(frame, Poll::Ready(None | Some(Err(_)))) {
            // Clearing the source both marks completion and releases the producer immediately.
            source.set(None);
        }
        frame
    }
}

impl StreamingResponse {
    /// Builds a streaming response from an already-encoded stream of body
    /// `frames`, served with `content_type`.
    ///
    /// Most callers want [`StreamingResponse::encode`], which frames a stream of
    /// handler messages in a negotiated [`StreamEncoding`]. This lower-level
    /// constructor forwards frames unchanged, including the first error.
    /// A poll that reports an error or normal end of stream drops the producer
    /// immediately. All subsequent polls return `None`.
    ///
    /// # Examples
    ///
    /// Use [`Self::into_parts`] to recover the headers along with the frames,
    /// or [`Self::into_frames`] if you need only the body.
    ///
    /// ```
    /// use futures_util::{StreamExt as _, stream};
    /// use http::{HeaderMap, HeaderValue};
    /// use rest_over_grpc::handling::Status;
    /// use rest_over_grpc::transcoding::StreamingResponse;
    ///
    /// # futures::executor::block_on(async {
    /// let frames = stream::iter([
    ///     Ok(b"data: hello\n\n".to_vec()),
    ///     Err(Status::internal("disconnected")),
    ///     Ok(b"data: ignored\n\n".to_vec()),
    /// ]);
    /// let mut response =
    ///     StreamingResponse::new(HeaderValue::from_static("text/event-stream"), frames);
    /// let mut headers = HeaderMap::new();
    /// headers.insert("x-trace", HeaderValue::from_static("abc"));
    /// response.merge_headers(headers);
    ///
    /// let (content_type, headers, mut frames) = response.into_parts();
    /// assert_eq!(content_type, "text/event-stream");
    /// assert_eq!(headers["x-trace"], "abc");
    /// assert_eq!(frames.next().await.unwrap().unwrap(), b"data: hello\n\n");
    /// assert_eq!(
    ///     frames.next().await.unwrap(),
    ///     Err(Status::internal("disconnected"))
    /// );
    /// assert!(frames.next().await.is_none());
    /// # });
    /// ```
    #[must_use]
    pub fn new<S>(content_type: HeaderValue, frames: S) -> Self
    where
        S: Stream<Item = Result<Vec<u8>, Status>> + Send + 'static,
    {
        Self::from_frames(content_type, RawFrames { source: Some(frames) }.boxed())
    }

    // The message encoders already stop at the first error.
    fn from_frames(content_type: HeaderValue, frames: FrameStream) -> Self {
        Self {
            content_type,
            headers: HeaderMap::new(),
            frames,
        }
    }

    /// Builds a streaming response by framing a stream of handler messages in
    /// the negotiated `encoding`.
    ///
    /// # Examples
    ///
    /// ```
    /// # fn main() {
    /// # {
    /// use futures_util::stream;
    /// use rest_over_grpc::handling::Status;
    /// use rest_over_grpc::transcoding::{StreamEncoding, StreamingResponse};
    /// use serde::Serialize;
    ///
    /// #[derive(Serialize)]
    /// struct Message {
    ///     n: u32,
    /// }
    ///
    /// let items = stream::iter(vec![Ok::<_, Status>(Message { n: 7 })]);
    /// let response = StreamingResponse::encode(items, StreamEncoding::Sse);
    /// assert_eq!(response.content_type(), "text/event-stream");
    /// # }
    /// # }
    /// ```
    #[must_use]
    pub fn encode<S, T>(items: S, encoding: StreamEncoding) -> Self
    where
        S: Stream<Item = Result<T, Status>> + Send + 'static,
        T: Serialize + 'static,
    {
        Self::from_frames(
            HeaderValue::from_static(encoding.content_type()),
            encode_frames(items, encoding).boxed(),
        )
    }

    /// Builds a streaming response while applying an `HttpRule.response_body`
    /// mapping to every streamed message.
    #[doc(hidden)]
    #[must_use]
    pub fn encode_response<S, T>(items: S, encoding: StreamEncoding, response_body: ResponseBodyKind) -> Self
    where
        S: Stream<Item = Result<T, Status>> + Send + 'static,
        T: Serialize + 'static,
    {
        Self::from_frames(
            HeaderValue::from_static(encoding.content_type()),
            encode_frames_response(items, encoding, response_body).boxed(),
        )
    }

    /// The `Content-Type` header value for this response's encoding.
    #[must_use]
    pub const fn content_type(&self) -> &HeaderValue {
        &self.content_type
    }

    /// The custom response headers to send with this streaming response
    /// (excluding the authoritative `Content-Type`).
    #[must_use]
    pub const fn headers(&self) -> &HeaderMap {
        &self.headers
    }

    /// Merges `headers` into this response's custom headers, preserving repeated
    /// values.
    ///
    /// Used by the generated streaming transcoder to apply the response headers a
    /// handler set on its [`Context`](crate::handling::Context). The headers are sent
    /// before the first body frame, so — unlike the buffered path — they must be
    /// set by the time the handler returns its stream.
    pub fn merge_headers(&mut self, headers: HeaderMap) {
        append_headers(&mut self.headers, headers);
        strip_uncontrolled_response_headers(&mut self.headers);
    }

    /// Consumes the response, returning its stream of encoded body frames.
    ///
    /// See [`Self::new`] for a raw frame example.
    #[must_use]
    pub fn into_frames(self) -> FrameStream {
        self.frames
    }

    /// Consumes the response, returning its content type, custom headers, and
    /// stream of encoded body frames.
    ///
    /// See [`Self::new`] for a raw frame example.
    #[must_use]
    pub fn into_parts(self) -> (HeaderValue, HeaderMap, FrameStream) {
        (self.content_type, self.headers, self.frames)
    }
}

impl fmt::Debug for StreamingResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StreamingResponse")
            .field("content_type", &self.content_type)
            .finish_non_exhaustive()
    }
}

/// The result of the transcode path: a unary RPC's buffered
/// [`HttpResponse`] or a server-streaming RPC's [`StreamingResponse`].
///
/// The `rest_over_grpc::build`-generated `try_transcode` / `transcode` return
/// this so a single transcode call serves both RPC shapes, and a serving adapter
/// can render each variant with the appropriate
/// [`http_body::Body`](https://docs.rs/http-body/latest/http_body/trait.Body.html).
///
/// # Examples
///
/// ```
/// # fn main() {
/// # {
/// use rest_over_grpc::transcoding::{HttpResponse, TranscodeResponse};
///
/// let unary: TranscodeResponse = HttpResponse::ok_json(b"{}".to_vec()).into();
/// assert!(matches!(unary, TranscodeResponse::Unary(_)));
/// # }
/// # }
/// ```
#[derive(Debug)]
pub enum TranscodeResponse {
    /// A unary (or otherwise fully buffered) response.
    Unary(HttpResponse),
    /// A server-streaming response with incrementally produced body frames.
    Streaming(StreamingResponse),
}

impl From<HttpResponse> for TranscodeResponse {
    fn from(response: HttpResponse) -> Self {
        Self::Unary(response)
    }
}

impl From<StreamingResponse> for TranscodeResponse {
    fn from(response: StreamingResponse) -> Self {
        Self::Streaming(response)
    }
}

/// A server-streaming failure observed *after* the response headers were sent,
/// carried as an [`http_body::Body`](https://docs.rs/http-body/latest/http_body/trait.Body.html) / stream error so the transport truncates
/// the response.
///
/// Shared by the streaming HTTP adapter and the optional `axum` integration.
#[cfg(any(test, feature = "serving", feature = "axum"))]
#[derive(Debug)]
pub(crate) struct StreamingError(pub(crate) Status);

#[cfg(any(test, feature = "serving", feature = "axum"))]
impl fmt::Display for StreamingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "server-streaming response failed: {} ({})", self.0.message(), self.0.code())
    }
}

#[cfg(any(test, feature = "serving", feature = "axum"))]
impl std::error::Error for StreamingError {}

/// Writes a streaming response's custom `headers` and its negotiated
/// `content_type` onto `dst`. The negotiated content type overrides custom
/// values.
#[cfg(any(test, feature = "serving", feature = "axum"))]
pub(crate) fn apply_stream_headers(dst: &mut HeaderMap, content_type: HeaderValue, mut headers: HeaderMap) {
    strip_uncontrolled_response_headers(&mut headers);
    // #[gamma::skip(stmt.delete_call, reason = "The unconditional HeaderMap::insert below replaces every appended CONTENT_TYPE value; both production callers supply freshly empty response headers")]
    headers.remove(header::CONTENT_TYPE);
    append_headers(dst, headers);
    let _ = dst.insert(header::CONTENT_TYPE, content_type);
}

#[cfg(test)]
mod tests {
    use futures_util::stream;

    use super::*;

    #[cfg(any(test, feature = "serving", feature = "axum"))]
    #[test]
    fn stream_headers_strip_hop_by_hop_and_replace_content_type() {
        let mut destination = HeaderMap::new();
        destination.insert(header::CONTENT_TYPE, HeaderValue::from_static("old"));
        let mut custom = HeaderMap::new();
        for name in [
            "connection",
            "keep-alive",
            "proxy-connection",
            "transfer-encoding",
            "content-length",
        ] {
            custom.insert(http::header::HeaderName::from_static(name), HeaderValue::from_static("close"));
        }
        custom.append(header::CONTENT_TYPE, HeaderValue::from_static("wrong1"));
        custom.append(header::CONTENT_TYPE, HeaderValue::from_static("wrong2"));
        custom.append("x-custom", HeaderValue::from_static("first"));
        custom.append("x-custom", HeaderValue::from_static("second"));
        apply_stream_headers(&mut destination, HeaderValue::from_static("text/event-stream"), custom);
        assert_eq!(
            destination.get_all(header::CONTENT_TYPE).iter().collect::<Vec<_>>(),
            [HeaderValue::from_static("text/event-stream")]
        );
        for name in [
            "connection",
            "keep-alive",
            "proxy-connection",
            "transfer-encoding",
            "content-length",
        ] {
            assert!(!destination.contains_key(name), "{name}");
        }
        assert_eq!(
            destination
                .get_all("x-custom")
                .iter()
                .map(|value| value.to_str().unwrap())
                .collect::<Vec<_>>(),
            ["first", "second"]
        );
    }

    #[test]
    fn streaming_response_debug_is_non_exhaustive() {
        let response = StreamingResponse::encode(stream::iter(vec![Ok::<_, Status>(1_u32)]), StreamEncoding::JsonArray);
        let debug = format!("{response:?}");
        assert!(debug.contains("StreamingResponse"));
        assert!(debug.contains("content_type"));
    }

    #[cfg(any(test, feature = "serving", feature = "axum"))]
    #[test]
    fn streaming_error_display_carries_message_and_code() {
        let rendered = StreamingError(Status::internal("boom")).to_string();
        assert!(rendered.contains("boom"));
        assert!(rendered.contains("server-streaming response failed"));
    }

    #[cfg(any(test, feature = "serving", feature = "axum"))]
    #[test]
    fn apply_stream_headers_keeps_content_type_authoritative() {
        let mut custom = http::HeaderMap::new();
        custom.append(http::header::SET_COOKIE, http::HeaderValue::from_static("a=1"));
        custom.append(http::header::SET_COOKIE, http::HeaderValue::from_static("b=2"));
        let _ = custom.insert(http::header::CONTENT_TYPE, http::HeaderValue::from_static("text/plain"));

        let mut dst = http::HeaderMap::new();
        apply_stream_headers(&mut dst, HeaderValue::from_static("application/json"), custom);

        assert_eq!(dst.get_all(http::header::CONTENT_TYPE).iter().count(), 1);
        assert_eq!(dst[http::header::CONTENT_TYPE], "application/json");
        assert_eq!(dst.get_all(http::header::SET_COOKIE).iter().count(), 2);
    }
}
