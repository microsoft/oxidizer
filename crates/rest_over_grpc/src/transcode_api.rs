// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! The trait describing the shape of a `rest_over_grpc::build`-generated
//! `Transcoder`.

use crate::transcoding::{HttpResponse, TranscodeResponse};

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

    /// Transcodes a request. By default, when [`try_transcode`](Self::try_transcode)
    /// returns `None`, this returns a JSON `404`. Implementations can override
    /// this method to provide a different fallback.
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
/// Forwarding both methods preserves any custom [`Transcode::transcode`] fallback.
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
