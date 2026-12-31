// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! What every load-test route does, independent of the router that reaches it.
//!
//! The Axum application is a routing table over [`Workload`]: each route maps
//! to one method here, and each application only converts the request body it receives and the
//! [`ReplyBody`] it gets back. Switching routers therefore changes only routing and request/response
//! body conversion, never the work a route does or the bytes it sends.

use std::borrow::Cow;
use std::error::Error;
use std::io::Write;
use std::num::NonZeroUsize;
use std::pin::pin;
use std::time::Duration;

use axum::http::{HeaderMap, HeaderValue, Response, StatusCode, header};
use bytes::Bytes;
use flate2::Compression;
use flate2::write::{GzEncoder, ZlibEncoder};
use http_body::Body;
use http_body_util::{BodyExt, Limited};
use http_load_models::AccessLog;
use ohno::AppError;
use performables::arc::Arc;
use serde::Serialize;
use tokio::time::sleep;

use crate::Args;
use crate::control::ControlPlane;
use crate::dependency::Dependency;
// Moderate chunks exercise repeated body writes on the streaming route without dominating
// handler overhead.
pub(crate) const RESPONSE_CHUNK_SIZE: usize = 1024 * 3;
// A short sequence keeps the streaming framing observable in each response.
pub(crate) const RESPONSE_CHUNK_COUNT: usize = 3;
pub(crate) const RESPONSE_BODY_LENGTH: NonZeroUsize =
    NonZeroUsize::new(RESPONSE_CHUNK_SIZE * RESPONSE_CHUNK_COUNT)
        .expect("the default response is not empty");

// Header value constants
pub(crate) const AAD_TOKEN_VALUE: header::HeaderValue = header::HeaderValue::from_static(
    // cspell: disable-next-line
    "Bearer XXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXX",
);

pub(crate) const CONTENT_TYPE_VALUE: header::HeaderValue =
    header::HeaderValue::from_static("application/octet-stream");
pub(crate) const CONTENT_TYPE_JSON: header::HeaderValue =
    header::HeaderValue::from_static("application/json");
pub(crate) const SERVER_VALUE: header::HeaderValue =
    header::HeaderValue::from_static("http_load_server");
pub(crate) const CACHE_CONTROL_VALUE: header::HeaderValue =
    header::HeaderValue::from_static("no-cache");
pub(crate) const TRACEPARENT_VALUE: header::HeaderValue =
    header::HeaderValue::from_static("00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01");
pub(crate) const USER_AGENT_VALUE: header::HeaderValue = header::HeaderValue::from_static(
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/135.0.0.0 Safari/537.36 Edg/135.0.0.0",
);

const TEXT_PLAIN: HeaderValue = HeaderValue::from_static("text/plain; charset=utf-8");

/// Largest request body the transform route will buffer.
///
/// The scenario posts a model of roughly 10 KB; the ceiling exists so a malformed or hostile
/// request cannot make the server allocate without bound. Eight MiB is an arbitrary defensive
/// ceiling with ample headroom for the current workload, not a supported benchmark payload size.
const MAX_TRANSFORM_BODY_BYTES: usize = 8 * 1024 * 1024;

/// A response whose body each router converts to its own body type.
pub(crate) type Reply = Response<ReplyBody>;

/// A response body, described independently of any router's body type.
#[derive(Debug)]
pub(crate) enum ReplyBody {
    /// No body.
    Empty,
    /// A body available in full.
    Full(Bytes),
    /// `length` zero bytes written in [`response_chunk_sizes`] chunks.
    ZeroChunks(usize),
}

/// Selects whether the response declares its size and is written in one piece, or streams chunks.
#[derive(Debug, Clone, Copy)]
pub(crate) enum ResponseLength {
    Declared,
    Unknown,
}

/// The sizes of the chunks a streamed request-response body of `length` bytes is written in.
pub(crate) fn response_chunk_sizes(length: usize) -> impl Iterator<Item = usize> {
    (0..length.div_ceil(RESPONSE_CHUNK_SIZE))
        .map(move |index| (length - index * RESPONSE_CHUNK_SIZE).min(RESPONSE_CHUNK_SIZE))
}

/// Everything a route needs, built once per serving core.
///
/// The downstream caller is supplied rather than built here: it has to be created on the runtime
/// that will serve, and only the caller knows which that is. The control plane is shared by every
/// core, so that a measurement window armed through any core covers every core's requests.
#[derive(Debug)]
pub(crate) struct Workload {
    args: Args,
    dependency: Option<Arc<Dependency>>,
    control: Arc<ControlPlane>,
    /// The declared-length request-response body, written in one piece as a typical handler does.
    response_body: Bytes,
}

impl Workload {
    pub(crate) fn new(
        args: Args,
        dependency: Option<Arc<Dependency>>,
        control: Arc<ControlPlane>,
    ) -> Self {
        let response_body = Bytes::from(vec![0_u8; args.response_body_bytes.get()]);
        Self {
            args,
            dependency,
            control,
            response_body,
        }
    }

    /// Counts one completed load request; control requests are not counted.
    pub(crate) fn count_request(&self) {
        self.control.count_request();
    }

    pub(crate) async fn hello_world(&self) -> Reply {
        self.apply_logical_latency().await;
        reply(StatusCode::OK)
            .header(header::CONTENT_TYPE, TEXT_PLAIN)
            .body(ReplyBody::Full(Bytes::from_static(b"Hello World!")))
            .expect("static response parts are valid")
    }

    /// Drains the request and answers with `--response-body-bytes` zero bytes: in one piece when
    /// the length is declared, and in chunks when it is not, as a streaming handler would.
    pub(crate) async fn request_response<B>(
        &self,
        body: B,
        response_length: ResponseLength,
    ) -> Reply
    where
        B: Body,
    {
        self.apply_logical_latency().await;
        if drain(body).await.is_err() {
            return empty(StatusCode::INTERNAL_SERVER_ERROR);
        }

        let length = self.args.response_body_bytes.get();
        let response = reply(StatusCode::OK)
            .header(header::CONTENT_TYPE, CONTENT_TYPE_VALUE)
            .header(header::CACHE_CONTROL, CACHE_CONTROL_VALUE)
            .header("traceparent", TRACEPARENT_VALUE)
            .header(header::AUTHORIZATION, AAD_TOKEN_VALUE)
            .header(header::USER_AGENT, USER_AGENT_VALUE);
        match response_length {
            ResponseLength::Declared => response
                .header(header::CONTENT_LENGTH, length)
                .body(ReplyBody::Full(self.response_body.clone())),
            ResponseLength::Unknown => response.body(ReplyBody::ZeroChunks(length)),
        }
        .expect("load-test response parts are valid")
    }

    /// Answers with a pre-serialized access log in the encoding the request accepts.
    pub(crate) async fn json<B>(&self, headers: &HeaderMap, body: B) -> Reply
    where
        B: Body,
    {
        self.apply_logical_latency().await;
        if drain(body).await.is_err() {
            return empty(StatusCode::INTERNAL_SERVER_ERROR);
        }

        let accept_encoding = headers
            .get(header::ACCEPT_ENCODING)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        let (body_bytes, content_encoding) =
            JSON_BODIES.with(|bodies| bodies.select(accept_encoding));

        let mut response = json_headers(reply(StatusCode::OK));
        if let Some(encoding) = content_encoding {
            response = response.header(header::CONTENT_ENCODING, encoding);
        }
        response
            .body(ReplyBody::Full(body_bytes))
            .expect("load-test response parts are valid")
    }

    /// Deserializes the posted access log, edits it, and serializes the result back.
    ///
    /// Every other JSON route answers from a body serialized once into a thread local, which
    /// measures the transport and leaves the application idle. This one does the work a service
    /// actually does per request: parse the request body, touch the model, and produce a fresh
    /// response body. That puts `serde` on the hot path and makes allocation scale with the
    /// payload, which is what separates a serving layer's fixed overhead from its behaviour under
    /// real work.
    pub(crate) async fn json_transform<B>(&self, body: B) -> Reply
    where
        B: Body<Error: Into<Box<dyn Error + Send + Sync>>>,
    {
        self.apply_logical_latency().await;
        transform_access_log(body)
            .await
            .unwrap_or_else(|_error| empty(StatusCode::BAD_REQUEST))
    }

    /// `TechEmpower` test type 1, "JSON serialization".
    ///
    /// The specification requires the object to be instantiated and serialized within the scope
    /// of each request rather than served from a cache, and requires `Server` and `Date` response
    /// headers. The server supplies `Date`; `Server` is set explicitly because the spec asks for
    /// it even when a framework would not normally send one, so that response sizes stay
    /// comparable across implementations.
    #[expect(
        clippy::unused_self,
        reason = "every route is a workload method so that routers dispatch to them alike"
    )]
    pub(crate) fn techempower_json(&self) -> Reply {
        #[derive(Serialize)]
        struct Message {
            message: &'static str,
        }

        let body = serde_json::to_vec(&Message {
            message: "Hello, World!",
        })
        .unwrap_or_default();

        reply(StatusCode::OK)
            .header(header::CONTENT_TYPE, CONTENT_TYPE_JSON)
            .header(header::SERVER, SERVER_VALUE)
            .body(ReplyBody::Full(Bytes::from(body)))
            .expect("static response parts are valid")
    }

    /// Serves a request by calling the configured downstream service.
    pub(crate) async fn dependency(&self) -> Reply {
        crate::dependency::reply(self.dependency.as_deref()).await
    }

    /// Arms the measurement window.
    pub(crate) fn control_start(&self) -> Reply {
        json_reply(StatusCode::OK, &self.control.start_ack())
    }

    /// Closes the measurement window and reports what the server spent in it.
    pub(crate) fn control_end(&self) -> Reply {
        match self.control.end() {
            Some(report) => json_reply(StatusCode::OK, &report),
            None => text_reply(
                StatusCode::CONFLICT,
                "no measurement window is armed; call /control/start first",
            ),
        }
    }

    async fn apply_logical_latency(&self) {
        if let Some(latency_ms) = self.args.logical_latency {
            let jitter = fastrand::f32().mul_add(0.4, 0.8);

            // Apply some randomness to the latency
            let latency = Duration::from_millis(latency_ms).mul_f32(jitter);

            sleep(latency).await;
        }
    }
}

/// Starts a response with `status`.
fn reply(status: StatusCode) -> axum::http::response::Builder {
    Response::builder().status(status)
}

/// A response with `status` and no body.
pub(crate) fn empty(status: StatusCode) -> Reply {
    reply(status)
        .body(ReplyBody::Empty)
        .expect("a status-only response is valid")
}

/// A plain-text response.
pub(crate) fn text_reply(status: StatusCode, text: impl Into<Cow<'static, str>>) -> Reply {
    let body = match text.into() {
        Cow::Borrowed(text) => Bytes::from_static(text.as_bytes()),
        Cow::Owned(text) => Bytes::from(text),
    };
    reply(status)
        .header(header::CONTENT_TYPE, TEXT_PLAIN)
        .body(ReplyBody::Full(body))
        .expect("a text response is valid")
}

/// A JSON response serialized from `value`.
pub(crate) fn json_reply(status: StatusCode, value: &impl Serialize) -> Reply {
    match serde_json::to_vec(value) {
        Ok(body) => reply(status)
            .header(header::CONTENT_TYPE, CONTENT_TYPE_JSON)
            .body(ReplyBody::Full(Bytes::from(body)))
            .expect("a JSON response is valid"),
        Err(_error) => empty(StatusCode::INTERNAL_SERVER_ERROR),
    }
}

/// The header set the JSON routes share, so they differ only in their body work.
fn json_headers(response: axum::http::response::Builder) -> axum::http::response::Builder {
    response
        .header(header::CONTENT_TYPE, CONTENT_TYPE_JSON)
        .header(header::CACHE_CONTROL, CACHE_CONTROL_VALUE)
        .header("traceparent", TRACEPARENT_VALUE)
        .header(header::AUTHORIZATION, AAD_TOKEN_VALUE)
        .header(header::USER_AGENT, USER_AGENT_VALUE)
}

/// Reads and discards the whole request body.
async fn drain<B: Body>(body: B) -> Result<(), B::Error> {
    let mut body = pin!(body);
    while let Some(frame) = body.frame().await {
        frame?;
    }
    Ok(())
}

async fn transform_access_log<B>(body: B) -> Result<Reply, AppError>
where
    B: Body<Error: Into<Box<dyn Error + Send + Sync>>>,
{
    let bytes = Limited::new(body, MAX_TRANSFORM_BODY_BYTES)
        .collect()
        .await
        .map_err(AppError::new)?
        .to_bytes();

    // Borrows from `bytes`, so the parse copies only the fields that need unescaping.
    let mut log: AccessLog<'_> = serde_json::from_slice(&bytes)?;

    log.status = 200;
    log.duration_ms = log.duration_ms.saturating_add(1);

    if let Some(tag) = log.tags.first_mut() {
        *tag = Cow::Borrowed("transformed");
    }

    let response = serde_json::to_vec(&log)?;

    // Deliberately the same header set as `/json`, so a comparison between the two routes differs
    // only in whether the server parsed and re-serialized the model.
    Ok(json_headers(reply(StatusCode::OK)).body(ReplyBody::Full(Bytes::from(response)))?)
}

/// The `/json` body, serialized and compressed once per thread.
struct JsonBodies {
    identity: Bytes,
    gzip: Bytes,
    deflate: Bytes,
    brotli: Bytes,
}

impl JsonBodies {
    /// Picks the encoding the client accepts, preferring brotli, then gzip, then deflate.
    fn select(&self, accept_encoding: &str) -> (Bytes, Option<&'static str>) {
        if accept_encoding.contains("br") {
            (self.brotli.clone(), Some("br"))
        } else if accept_encoding.contains("gzip") {
            (self.gzip.clone(), Some("gzip"))
        } else if accept_encoding.contains("deflate") {
            (self.deflate.clone(), Some("deflate"))
        } else {
            (self.identity.clone(), None)
        }
    }
}

thread_local! {
    static JSON_BODIES: JsonBodies = {
        let log = http_load_models::sample_access_log();
        let json = serde_json::to_vec(&log).expect("Failed to serialize JSON");

        // Pre-compute gzip compressed body
        let mut gzip_encoder = GzEncoder::new(Vec::new(), Compression::fast());
        gzip_encoder.write_all(&json).expect("Failed to write gzip");
        let gzip = Bytes::from(gzip_encoder.finish().expect("Failed to finish gzip"));

        // Pre-compute deflate compressed body (using zlib format per HTTP spec RFC 1950)
        let mut deflate_encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
        deflate_encoder.write_all(&json).expect("Failed to write deflate");
        let deflate = Bytes::from(deflate_encoder.finish().expect("Failed to finish deflate"));

        // Pre-compute brotli compressed body
        let mut brotli_buf = Vec::new();
        {
            // Quality 1 (fast) with default lgwin and lgblock
            let mut brotli_encoder = brotli::CompressorWriter::new(&mut brotli_buf, 4096, 1, 22);
            brotli_encoder.write_all(&json).expect("Failed to write brotli");
            // Drop flushes and finalizes the stream
        }
        let brotli = Bytes::from(brotli_buf);

        JsonBodies {
            identity: Bytes::from(json),
            gzip,
            deflate,
            brotli,
        }
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn response_chunks_cover_the_length_with_a_short_last_chunk() {
        let sizes = |length| response_chunk_sizes(length).collect::<Vec<_>>();
        assert_eq!(sizes(RESPONSE_BODY_LENGTH.get()), [3072, 3072, 3072]);
        assert_eq!(sizes(10240), [3072, 3072, 3072, 1024]);
        assert_eq!(sizes(1), [1]);
    }

    #[test]
    fn json_body_prefers_brotli_then_gzip_then_deflate() {
        let bodies = JsonBodies {
            identity: Bytes::from_static(b"identity"),
            gzip: Bytes::from_static(b"gzip"),
            deflate: Bytes::from_static(b"deflate"),
            brotli: Bytes::from_static(b"br"),
        };

        for (accept_encoding, encoding) in [
            ("gzip, deflate, br", Some("br")),
            ("deflate, gzip", Some("gzip")),
            ("deflate", Some("deflate")),
            ("", None),
        ] {
            let (body, selected) = bodies.select(accept_encoding);
            assert_eq!(selected, encoding);
            assert_eq!(&*body, encoding.unwrap_or("identity").as_bytes());
        }
    }
}
