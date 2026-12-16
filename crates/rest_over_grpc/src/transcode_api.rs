// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! The trait describing the shape of a `rest_over_grpc::build`-generated
//! `Transcoder`.

use crate::transcoding::{HttpResponse, TranscodeResponse};
#[cfg(test)]
use crate::{stream::StreamEncoding, transcode_response::StreamingResponse};

/// Resolves HTTP requests, invokes generated service handlers, and returns
/// buffered or streaming JSON responses.
///
/// Generated transcoders and `Arc`-wrapped transcoders implement this trait.
pub trait Transcode: Sync {
    /// Resolves `method` + `target` to a generated route, transcodes the request
    /// into the RPC's message, invokes the handler, and transcodes the reply back
    /// to JSON.
    ///
    /// Returns `None` when no generated route matches.
    ///
    /// Use this instead of [`transcode`](Self::transcode) when composing
    /// generated routes with hand-written routes or a custom fallback. See the
    /// runnable [`custom_fallback` example].
    ///
    /// [`custom_fallback` example]: https://github.com/microsoft/oxidizer/blob/main/crates/rest_over_grpc_examples/examples/transcoding/custom_fallback.rs
    fn try_transcode(
        &self,
        method: &str,
        target: &str,
        headers: http::HeaderMap,
        body: &[u8],
    ) -> impl core::future::Future<Output = Option<TranscodeResponse>> + Send;

    /// Like [`try_transcode`](Self::try_transcode), but also forwards incoming
    /// HTTP request [`Extensions`](http::Extensions) to the handler.
    ///
    /// The default implementation discards `extensions` and delegates to
    /// [`try_transcode`](Self::try_transcode). Generated transcoders override
    /// this method to populate [`Context::request_extensions`](crate::handling::Context::request_extensions)
    /// (and, via the `tonic` bridge, `tonic::Request::extensions_mut()`).
    fn try_transcode_with_extensions(
        &self,
        method: &str,
        target: &str,
        headers: http::HeaderMap,
        extensions: http::Extensions,
        body: &[u8],
    ) -> impl core::future::Future<Output = Option<TranscodeResponse>> + Send {
        let _ = extensions;
        self.try_transcode(method, target, headers, body)
    }

    /// Transcodes a request, returning a JSON `404` for an unmatched route.
    ///
    /// The runnable [`basic_transcode` example] demonstrates both unary and
    /// streaming responses.
    ///
    /// [`basic_transcode` example]: https://github.com/microsoft/oxidizer/blob/main/crates/rest_over_grpc_examples/examples/transcoding/basic_transcode.rs
    fn transcode(
        &self,
        method: &str,
        target: &str,
        headers: http::HeaderMap,
        body: &[u8],
    ) -> impl core::future::Future<Output = TranscodeResponse> + Send {
        async move {
            self.try_transcode(method, target, headers, body)
                .await
                .unwrap_or_else(|| TranscodeResponse::Unary(HttpResponse::not_found()))
        }
    }

    /// Like [`transcode`](Self::transcode), but also forwards incoming HTTP
    /// request [`Extensions`](http::Extensions) to the handler.
    fn transcode_with_extensions(
        &self,
        method: &str,
        target: &str,
        headers: http::HeaderMap,
        extensions: http::Extensions,
        body: &[u8],
    ) -> impl core::future::Future<Output = TranscodeResponse> + Send {
        async move {
            self.try_transcode_with_extensions(method, target, headers, extensions, body)
                .await
                .unwrap_or_else(|| TranscodeResponse::Unary(HttpResponse::not_found()))
        }
    }
}

/// Forwards to the wrapped transcoder, so an `Arc`-shared `Transcoder` (cloned
/// cheaply into an adapter) still implements [`Transcode`].
impl<D: Transcode + Send> Transcode for std::sync::Arc<D> {
    fn try_transcode(
        &self,
        method: &str,
        target: &str,
        headers: http::HeaderMap,
        body: &[u8],
    ) -> impl core::future::Future<Output = Option<TranscodeResponse>> + Send {
        (**self).try_transcode(method, target, headers, body)
    }

    fn try_transcode_with_extensions(
        &self,
        method: &str,
        target: &str,
        headers: http::HeaderMap,
        extensions: http::Extensions,
        body: &[u8],
    ) -> impl core::future::Future<Output = Option<TranscodeResponse>> + Send {
        (**self).try_transcode_with_extensions(method, target, headers, extensions, body)
    }
}

/// Constructs a [`Transcode`] transcoder around `tonic` service handlers using
/// either an explicit authorization guard or an externally-authenticated
/// bridge.
///
/// Generated `Transcoder` types implement this trait when `tonic` bridge
/// emission is enabled (the default), mirroring `{Service}RestBridge::with_guard`
/// and `{Service}RestBridge::externally_authenticated`. Serving wrappers can
/// bound on `T: TonicTranscoder<H>` and construct a transcoder generically
/// without naming `{Service}RestBridge` directly.
///
/// For a single-service transcoder, `H` is the `tonic` service implementation.
/// For a multi-service transcoder, `H` is the tuple of service implementations
/// `(H0, H1, ...)`.
pub trait TonicTranscoder<H>: Transcode + Sized {
    /// Request metadata type passed to a [`with_guard`](Self::with_guard)
    /// authorization function (for generated `tonic` bridges,
    /// `tonic::metadata::MetadataMap`).
    type GuardMetadata;

    /// Error type returned by a [`with_guard`](Self::with_guard) authorization
    /// function (for generated `tonic` bridges, `tonic::Status`).
    type GuardError;

    /// Transcoder type returned by [`with_guard`](Self::with_guard) for a given
    /// guard `G`.
    type Guarded<G>: Transcode + Send
    where
        G: Fn(&Self::GuardMetadata) -> Result<(), Self::GuardError> + Clone + Send + Sync;

    /// Wraps `handlers` in guarded bridges that run `guard` on each request's
    /// metadata before invoking the underlying handler.
    #[must_use]
    fn with_guard<G>(handlers: H, guard: G) -> Self::Guarded<G>
    where
        G: Fn(&Self::GuardMetadata) -> Result<(), Self::GuardError> + Clone + Send + Sync;

    /// Wraps `handlers` in externally-authenticated bridges and returns the
    /// resulting transcoder.
    ///
    /// Tonic transport interceptors do not run on REST calls. Only call this
    /// when an upstream layer enforces equivalent authentication and
    /// authorization before requests reach the transcoder.
    #[must_use]
    fn externally_authenticated(handlers: H) -> Self;
}

impl<H, D: TonicTranscoder<H> + Send> TonicTranscoder<H> for std::sync::Arc<D> {
    type GuardMetadata = D::GuardMetadata;
    type GuardError = D::GuardError;
    type Guarded<G>
        = std::sync::Arc<D::Guarded<G>>
    where
        G: Fn(&Self::GuardMetadata) -> Result<(), Self::GuardError> + Clone + Send + Sync;

    fn with_guard<G>(handlers: H, guard: G) -> Self::Guarded<G>
    where
        G: Fn(&Self::GuardMetadata) -> Result<(), Self::GuardError> + Clone + Send + Sync,
    {
        std::sync::Arc::new(D::with_guard(handlers, guard))
    }

    fn externally_authenticated(handlers: H) -> Self {
        Self::new(D::externally_authenticated(handlers))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    /// A minimal transcoder that matches no route, used to check that the `Arc`
    /// forwarding impl delegates to the wrapped transcoder.
    struct NoRoute;

    impl Transcode for NoRoute {
        fn try_transcode(
            &self,
            _method: &str,
            _target: &str,
            _headers: http::HeaderMap,
            _body: &[u8],
        ) -> impl core::future::Future<Output = Option<TranscodeResponse>> + Send {
            core::future::ready(None)
        }
    }

    #[test]
    fn arc_forwards_try_transcode() {
        let transcoder = Arc::new(NoRoute);
        let result = futures::executor::block_on(transcoder.try_transcode("GET", "/x", http::HeaderMap::new(), b""));
        assert!(result.is_none());
    }

    /// A transcoder that always answers with a server-streaming response, used to
    /// exercise `transcode`'s streaming branch.
    struct StreamingRoute;

    impl Transcode for StreamingRoute {
        fn try_transcode(
            &self,
            _method: &str,
            _target: &str,
            _headers: http::HeaderMap,
            _body: &[u8],
        ) -> impl core::future::Future<Output = Option<TranscodeResponse>> + Send {
            let items = futures_util::stream::iter(vec![Ok::<u32, crate::handling::Status>(1)]);
            let streaming = StreamingResponse::encode(items, StreamEncoding::JsonArray);
            core::future::ready(Some(TranscodeResponse::Streaming(streaming)))
        }
    }

    /// Classifies a [`TranscodeResponse`] as `("unary", status)` or
    /// `("streaming", 200 OK)`. Both `transcode` tests share it, so each variant
    /// arm is exercised by one of them — there is no arm a passing test can never
    /// take.
    fn classify(response: TranscodeResponse) -> (&'static str, http::StatusCode) {
        match response {
            TranscodeResponse::Unary(unary) => ("unary", unary.status()),
            TranscodeResponse::Streaming(_) => ("streaming", http::StatusCode::OK),
        }
    }

    #[test]
    fn transcode_answers_unmatched_route_with_a_404() {
        let response = futures::executor::block_on(NoRoute.transcode("GET", "/x", http::HeaderMap::new(), b""));
        assert_eq!(classify(response), ("unary", http::StatusCode::NOT_FOUND));
    }

    #[test]
    fn transcode_forwards_a_matched_streaming_response() {
        let response = futures::executor::block_on(StreamingRoute.transcode("GET", "/x", http::HeaderMap::new(), b""));
        assert_eq!(classify(response), ("streaming", http::StatusCode::OK));
    }

    #[test]
    fn arc_and_default_transcode_with_extensions_forward_extensions() {
        #[derive(Clone)]
        struct Tag(&'static str);

        struct EchoTag;

        impl Transcode for EchoTag {
            fn try_transcode(
                &self,
                _method: &str,
                _target: &str,
                _headers: http::HeaderMap,
                _body: &[u8],
            ) -> impl core::future::Future<Output = Option<TranscodeResponse>> + Send {
                core::future::ready(None)
            }

            fn try_transcode_with_extensions(
                &self,
                _method: &str,
                _target: &str,
                _headers: http::HeaderMap,
                extensions: http::Extensions,
                _body: &[u8],
            ) -> impl core::future::Future<Output = Option<TranscodeResponse>> + Send {
                let tag = extensions.get::<Tag>().map_or("missing", |t| t.0);
                core::future::ready(Some(TranscodeResponse::Unary(HttpResponse::ok_json(tag.as_bytes().to_vec()))))
            }
        }

        let mut extensions = http::Extensions::new();
        extensions.insert(Tag("verified"));

        let transcoder = Arc::new(EchoTag);
        let response =
            futures::executor::block_on(transcoder.transcode_with_extensions("GET", "/x", http::HeaderMap::new(), extensions, b""));
        let TranscodeResponse::Unary(unary) = response else {
            panic!("expected unary response");
        };
        assert_eq!(unary.body(), b"verified");

        let missing = futures::executor::block_on(NoRoute.transcode_with_extensions(
            "GET",
            "/x",
            http::HeaderMap::new(),
            http::Extensions::new(),
            b"",
        ));
        assert_eq!(classify(missing), ("unary", http::StatusCode::NOT_FOUND));
    }
}
