// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! The trait describing the shape of a `rest_over_grpc::build`-generated
//! `Transcoder`.

use crate::transcoding::{HttpResponse, TranscodeResponse};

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

    /// Transcodes a request. By default, when [`try_transcode`](Self::try_transcode)
    /// returns `None`, this returns a JSON `404`. Implementations can override
    /// this method to provide a different fallback.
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

    fn transcode(
        &self,
        method: &str,
        target: &str,
        headers: http::HeaderMap,
        body: &[u8],
    ) -> impl core::future::Future<Output = TranscodeResponse> + Send {
        (**self).transcode(method, target, headers, body)
    }
}
