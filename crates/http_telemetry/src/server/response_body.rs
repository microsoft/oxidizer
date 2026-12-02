// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! The response body wrapper, which emits the event of a request when its response body ends.

use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::pin::Pin;
use std::task::{Context, Poll};

use bytesbuf::BytesView;
use http::header::TRANSFER_ENCODING;
use http::{Method, StatusCode, Version};
use http_body::{Body, Frame, SizeHint};
use http_extensions::body::{Content, StreamingBody};
use http_extensions::{HttpError, HttpResponse};
use http_headers::headers::{ContentLength, ContentLengthOwned};

use super::request::{RequestEnd, ServerRequest};
use crate::drop_guard::TelemetryDropGuard;

pub(crate) fn emit_when_body_ends(mut guard: TelemetryDropGuard<ServerRequest>, response: HttpResponse) -> HttpResponse {
    let status_code = response.status();
    // A server sends no content for a body at its end, nor for these responses (RFC 9110, sections
    // 9.3.2, 9.3.6, 15.2, 15.3.5 and 15.4.5), and can drop their body without a poll. So their
    // request ends when the handler returns.
    //
    // A panic in `is_end_stream` or `size_hint` of the body is not caught, here or in
    // `TelemetryBody::drop`, so it emits no event. This is deliberate: such a panic is rare, and
    // catching it would slow down every request.
    let no_content = response.body().is_end_stream()
        || guard.request.method == Method::HEAD
        || (guard.request.method == Method::CONNECT && status_code.is_success())
        || status_code.is_informational()
        || status_code == StatusCode::NO_CONTENT
        || status_code == StatusCode::NOT_MODIFIED;
    if no_content {
        guard.emit(RequestEnd::Complete(status_code));
        return response;
    }

    // A body with a declared length ends at that length over HTTP/1.0 and HTTP/1.1 only, and only when
    // no `Transfer-Encoding` frames the body. Chunked framing, HTTP/2 and HTTP/3 let trailers follow
    // the content (RFC 9112, sections 6.3 and 7.1, RFC 9113, section 8.1, and RFC 9114, section 4.1).
    let content_length = (matches!(guard.request.version, Version::HTTP_10 | Version::HTTP_11)
        && !response.headers().contains_key(TRANSFER_ENCODING))
    .then(|| {
        ContentLength::view(response.headers())
            .ok()
            .flatten()
            .map(ContentLengthOwned::get)
            .or_else(|| response.body().size_hint().exact())
    })
    .flatten();
    response.map(|body| {
        // TODO: Decide whether a buffered body can complete telemetry here instead of becoming a stream.
        body.map(|content| {
            Ok(Content::Streaming(StreamingBody::new(TelemetryBody {
                inner: content,
                guard,
                status_code,
                content_length,
                bytes_read: 0,
            })))
        })
        .expect("map fails only for a consumed body, which is at its end, so the check above rules it out")
    })
}

struct TelemetryBody {
    inner: Content,
    guard: TelemetryDropGuard<ServerRequest>,
    status_code: StatusCode,
    content_length: Option<u64>,
    bytes_read: u64,
}

impl Body for TelemetryBody {
    type Data = BytesView;
    type Error = HttpError;

    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<Frame<BytesView>, HttpError>>> {
        let this = &mut *self;
        let polled = catch_unwind(AssertUnwindSafe(|| {
            let poll = match &mut this.inner {
                Content::Bytes(bytes) => {
                    let bytes = std::mem::take(bytes);
                    Poll::Ready((!bytes.is_empty()).then(|| Ok(Frame::data(bytes))))
                }
                Content::Streaming(body) => Pin::new(body).poll_frame(cx),
            };
            let ended = matches!(&poll, Poll::Ready(Some(Ok(frame))) if frame.is_data()) && this.is_end_stream();
            (poll, ended)
        }));
        let (poll, ended) = match polled {
            Ok(polled) => polled,
            Err(payload) => {
                this.guard.emit(RequestEnd::Panic(Some(this.status_code)));
                resume_unwind(payload)
            }
        };
        match &poll {
            Poll::Ready(None) => this.guard.emit(RequestEnd::Complete(this.status_code)),
            Poll::Ready(Some(Ok(frame))) => {
                if let Some(data) = frame.data_ref() {
                    this.bytes_read += data.len() as u64;
                    if let Some(buffer) = &mut this.guard.request.response_body_buffer {
                        // #[gamma::skip(cond.always_false, tag = "equivalent", reason = "push makes the same text as push_last either way; push_last only saves a copy when no bytes came before.")]
                        if ended {
                            buffer.push_last(data);
                        } else {
                            buffer.push(data);
                        }
                    }
                }
                if ended || frame.is_trailers() {
                    this.guard.emit(RequestEnd::Complete(this.status_code));
                }
            }
            Poll::Ready(Some(Err(error))) => this.guard.emit(RequestEnd::Error(error, Some(this.status_code))),
            Poll::Pending => {}
        }
        poll
    }

    fn size_hint(&self) -> SizeHint {
        match &self.inner {
            Content::Bytes(bytes) => SizeHint::with_exact(bytes.len() as u64),
            Content::Streaming(body) => body.size_hint(),
        }
    }

    fn is_end_stream(&self) -> bool {
        match &self.inner {
            Content::Bytes(bytes) => bytes.is_empty(),
            Content::Streaming(body) => body.is_end_stream(),
        }
    }
}

impl Drop for TelemetryBody {
    fn drop(&mut self) {
        if std::thread::panicking() {
            return;
        }
        if self.is_end_stream() || self.content_length == Some(self.bytes_read) {
            self.guard.emit(RequestEnd::Complete(self.status_code));
        } else {
            self.guard.emit(RequestEnd::Abandoned(Some(self.status_code)));
        }
    }
}
