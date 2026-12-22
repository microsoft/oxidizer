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
///
/// # Implementing composing wrappers
///
/// A wrapper or middleware that implements `Transcode` by delegating to an
/// inner `Transcode` **must** also forward both
/// [`try_transcode_with_extensions`](Self::try_transcode_with_extensions) and
/// [`transcode_with_extensions`](Self::transcode_with_extensions) (as well as
/// [`transcode`](Self::transcode) if the inner type customizes it). The default
/// implementations of `try_transcode_with_extensions` and
/// `transcode_with_extensions` discard incoming [`http::Extensions`] and
/// delegate to [`try_transcode`](Self::try_transcode) and
/// [`transcode`](Self::transcode), so a wrapper that does not forward them will
/// silently drop request extensions.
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
    /// Composing wrappers that delegate to an inner [`Transcode`] must forward
    /// this method to avoid silently dropping request extensions.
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
    /// The default [`transcode_with_extensions`](Self::transcode_with_extensions)
    /// implementation delegates to this method after discarding the extension
    /// map, so custom `transcode` overrides for fallback or response wrapping
    /// remain invoked regardless of incoming [`http::Extensions`]. Types that
    /// override both `transcode` and `transcode_with_extensions` must
    /// explicitly preserve any custom fallback or response-wrapping behavior on
    /// both paths.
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
    ///
    /// The default implementation discards `extensions` and delegates to
    /// [`transcode`](Self::transcode), preserving existing custom `transcode`
    /// overrides regardless of incoming extensions. Generated transcoders
    /// override this method to delegate to
    /// [`try_transcode_with_extensions`](Self::try_transcode_with_extensions)
    /// and return a JSON `404` for an unmatched route. Composing wrappers that
    /// delegate to an inner [`Transcode`] must forward this method to avoid
    /// silently dropping request extensions.
    fn transcode_with_extensions(
        &self,
        method: &str,
        target: &str,
        headers: http::HeaderMap,
        extensions: http::Extensions,
        body: &[u8],
    ) -> impl core::future::Future<Output = TranscodeResponse> + Send {
        let _ = extensions;
        self.transcode(method, target, headers, body)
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

    fn transcode(
        &self,
        method: &str,
        target: &str,
        headers: http::HeaderMap,
        body: &[u8],
    ) -> impl core::future::Future<Output = TranscodeResponse> + Send {
        (**self).transcode(method, target, headers, body)
    }

    fn transcode_with_extensions(
        &self,
        method: &str,
        target: &str,
        headers: http::HeaderMap,
        extensions: http::Extensions,
        body: &[u8],
    ) -> impl core::future::Future<Output = TranscodeResponse> + Send {
        (**self).transcode_with_extensions(method, target, headers, extensions, body)
    }
}

/// Finalizes an unarmed transcoder builder into a runnable [`Transcode`]
/// implementation after acknowledging external authentication.
///
/// Generated `Transcoder::from_tonic(...)` returns an unarmed builder that
/// intentionally does **not** implement [`Transcode`] until an authorization
/// strategy is chosen: either call `.with_guard(guard)` on the builder, or
/// pass the builder to an auth-enforcing wrapper bounded on
/// `TranscodeBuilder`, which calls
/// [`externally_authenticated`](Self::externally_authenticated).
pub trait TranscodeBuilder {
    /// The armed [`Transcode`] implementation produced by
    /// [`externally_authenticated`](Self::externally_authenticated).
    type Output: Transcode;

    /// Arms this builder by acknowledging that authorization is enforced
    /// externally before requests reach the transcoder.
    ///
    /// Tonic transport interceptors do not run on REST calls. Only call this
    /// when an upstream layer enforces equivalent authentication and
    /// authorization before requests reach the transcoder.
    #[must_use]
    fn externally_authenticated(self) -> Self::Output;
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
    fn try_transcode_with_extensions_defaults_to_try_transcode() {
        #[derive(Clone)]
        struct Extra;

        let mut extensions = http::Extensions::new();
        extensions.insert(Extra);

        let unmatched = futures::executor::block_on(NoRoute.try_transcode_with_extensions(
            "GET",
            "/x",
            http::HeaderMap::new(),
            extensions.clone(),
            b"",
        ));
        assert!(unmatched.is_none());

        let matched =
            futures::executor::block_on(StreamingRoute.try_transcode_with_extensions("GET", "/x", http::HeaderMap::new(), extensions, b""));
        assert_eq!(classify(matched.unwrap()), ("streaming", http::StatusCode::OK));
    }

    #[test]
    fn arc_forwards_try_transcode_with_extensions_and_transcode_with_extensions() {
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

            fn transcode_with_extensions(
                &self,
                _method: &str,
                _target: &str,
                _headers: http::HeaderMap,
                extensions: http::Extensions,
                _body: &[u8],
            ) -> impl core::future::Future<Output = TranscodeResponse> + Send {
                let tag = extensions.get::<Tag>().map_or("missing", |t| t.0);
                core::future::ready(TranscodeResponse::Unary(HttpResponse::json(
                    http::StatusCode::ACCEPTED,
                    format!("ext:{tag}").into_bytes(),
                )))
            }
        }

        let mut extensions = http::Extensions::new();
        extensions.insert(Tag("verified"));

        let transcoder = Arc::new(EchoTag);
        let direct = futures::executor::block_on(transcoder.try_transcode_with_extensions(
            "GET",
            "/x",
            http::HeaderMap::new(),
            extensions.clone(),
            b"",
        ));
        let Some(TranscodeResponse::Unary(direct)) = direct else {
            panic!("expected Some(Unary) response");
        };
        assert_eq!(direct.body(), b"verified");

        let response =
            futures::executor::block_on(transcoder.transcode_with_extensions("GET", "/x", http::HeaderMap::new(), extensions, b""));
        let TranscodeResponse::Unary(unary) = response else {
            panic!("expected unary response");
        };
        assert_eq!(unary.status(), http::StatusCode::ACCEPTED);
        assert_eq!(unary.body(), b"ext:verified");
    }

    #[test]
    fn transcode_with_extensions_default_returns_404_for_unmatched_route() {
        #[derive(Clone)]
        struct Tag;

        let mut extensions = http::Extensions::new();
        extensions.insert(Tag);
        let missing = futures::executor::block_on(NoRoute.transcode_with_extensions("GET", "/x", http::HeaderMap::new(), extensions, b""));
        assert_eq!(classify(missing), ("unary", http::StatusCode::NOT_FOUND));
    }

    #[test]
    fn transcode_with_extensions_preserves_custom_transcode_regardless_of_extensions() {
        #[derive(Clone)]
        struct Tag;

        struct CustomTranscode;

        impl Transcode for CustomTranscode {
            fn try_transcode(
                &self,
                _method: &str,
                _target: &str,
                _headers: http::HeaderMap,
                _body: &[u8],
            ) -> impl core::future::Future<Output = Option<TranscodeResponse>> + Send {
                core::future::ready(None)
            }

            fn transcode(
                &self,
                _method: &str,
                _target: &str,
                _headers: http::HeaderMap,
                _body: &[u8],
            ) -> impl core::future::Future<Output = TranscodeResponse> + Send {
                core::future::ready(TranscodeResponse::Unary(HttpResponse::json(
                    http::StatusCode::IM_A_TEAPOT,
                    b"custom-transcode".to_vec(),
                )))
            }
        }

        // Empty extensions preserve custom `transcode` directly and through `Arc`.
        let direct = futures::executor::block_on(CustomTranscode.transcode_with_extensions(
            "GET",
            "/x",
            http::HeaderMap::new(),
            http::Extensions::new(),
            b"",
        ));
        let TranscodeResponse::Unary(direct) = direct else {
            panic!("expected unary response");
        };
        assert_eq!(direct.status(), http::StatusCode::IM_A_TEAPOT);
        assert_eq!(direct.body(), b"custom-transcode");

        let arc = Arc::new(CustomTranscode);
        let arc_plain = futures::executor::block_on(arc.transcode("GET", "/x", http::HeaderMap::new(), b""));
        let TranscodeResponse::Unary(arc_plain) = arc_plain else {
            panic!("expected unary response");
        };
        assert_eq!(arc_plain.status(), http::StatusCode::IM_A_TEAPOT);
        assert_eq!(arc_plain.body(), b"custom-transcode");

        // Non-empty unrelated extensions also preserve custom `transcode`.
        let mut non_empty = http::Extensions::new();
        non_empty.insert(Tag);
        let with_ext = futures::executor::block_on(CustomTranscode.transcode_with_extensions(
            "GET",
            "/x",
            http::HeaderMap::new(),
            non_empty.clone(),
            b"",
        ));
        let TranscodeResponse::Unary(with_ext) = with_ext else {
            panic!("expected unary response");
        };
        assert_eq!(with_ext.status(), http::StatusCode::IM_A_TEAPOT);
        assert_eq!(with_ext.body(), b"custom-transcode");

        let arc_ext = futures::executor::block_on(arc.transcode_with_extensions("GET", "/x", http::HeaderMap::new(), non_empty, b""));
        let TranscodeResponse::Unary(arc_ext) = arc_ext else {
            panic!("expected unary response");
        };
        assert_eq!(arc_ext.status(), http::StatusCode::IM_A_TEAPOT);
        assert_eq!(arc_ext.body(), b"custom-transcode");
    }
}
