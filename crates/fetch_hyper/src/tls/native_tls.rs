// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Platform native TLS connector implementation.

use std::io::IoSlice;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};

use fetch_options::RequestFilter;
use http::Uri;
use hyper::rt::{Read, ReadBufCursor, Write};
use hyper_util::client::legacy::connect::{Connected, Connection};
use hyper_util::rt::TokioIo;
use seatbelt::RecoveryInfo;

use crate::connection::hyper_connector_adapter::HyperConnectorAdapter;
use crate::{Connect, HyperIo};

type BoxError = Box<dyn std::error::Error + Send + Sync>;
type RecordedErrorKind = Arc<Mutex<Option<std::io::ErrorKind>>>;

#[derive(Debug)]
struct HttpsRequired;

impl std::fmt::Display for HttpsRequired {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("https required but URI was not https")
    }
}

impl std::error::Error for HttpsRequired {}

#[derive(Debug)]
struct UnsupportedScheme(String);

impl std::fmt::Display for UnsupportedScheme {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "unsupported URI scheme: {}", self.0)
    }
}

impl std::error::Error for UnsupportedScheme {}

#[derive(Debug)]
struct MissingScheme;

impl std::fmt::Display for MissingScheme {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("URI scheme is required")
    }
}

impl std::error::Error for MissingScheme {}

#[cfg_attr(
    windows,
    expect(
        clippy::large_enum_variant,
        reason = "boxing the established connection adds a heap allocation to every successful native TLS connection"
    )
)]
pub(crate) enum NativeTlsStream<S> {
    Http(S),
    Https(TokioIo<tokio_native_tls::TlsStream<TokioIo<RecordingIo<S>>>>),
}

// Pure I/O forwarding preserves the behavior of the wrapped HTTP/TLS stream;
// mutating these methods only creates equivalent behavior or artificial hangs.
#[cfg_attr(coverage_nightly, coverage(off))]
impl<S: Read + Write + Unpin> Read for NativeTlsStream<S> {
    fn poll_read(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: ReadBufCursor<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Self::Http(stream) => Pin::new(stream).poll_read(cx, buf),
            Self::Https(stream) => Pin::new(stream).poll_read(cx, buf),
        }
    }
}

#[cfg_attr(coverage_nightly, coverage(off))]
impl<S: Read + Write + Unpin> Write for NativeTlsStream<S> {
    fn poll_write(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<std::io::Result<usize>> {
        match self.get_mut() {
            Self::Http(stream) => Pin::new(stream).poll_write(cx, buf),
            Self::Https(stream) => Pin::new(stream).poll_write(cx, buf),
        }
    }

    fn poll_write_vectored(self: Pin<&mut Self>, cx: &mut Context<'_>, bufs: &[IoSlice<'_>]) -> Poll<std::io::Result<usize>> {
        match self.get_mut() {
            Self::Http(stream) => Pin::new(stream).poll_write_vectored(cx, bufs),
            Self::Https(stream) => Pin::new(stream).poll_write_vectored(cx, bufs),
        }
    }

    fn is_write_vectored(&self) -> bool {
        match self {
            Self::Http(stream) => stream.is_write_vectored(),
            Self::Https(stream) => stream.is_write_vectored(),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Self::Http(stream) => Pin::new(stream).poll_flush(cx),
            Self::Https(stream) => Pin::new(stream).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Self::Http(stream) => Pin::new(stream).poll_shutdown(cx),
            Self::Https(stream) => Pin::new(stream).poll_shutdown(cx),
        }
    }
}

impl<S: HyperIo + Unpin> Connection for NativeTlsStream<S> {
    fn connected(&self) -> Connected {
        match self {
            Self::Http(stream) => stream.connected(),
            Self::Https(stream) => {
                let connected = stream.inner().get_ref().get_ref().get_ref().inner().inner.connected();
                if negotiated_h2(stream.inner().get_ref()) {
                    connected.negotiated_h2()
                } else {
                    connected
                }
            }
        }
    }
}

#[cfg_attr(coverage_nightly, coverage(off))]
fn negotiated_h2<S: std::io::Read + std::io::Write>(stream: &native_tls::TlsStream<S>) -> bool {
    stream.negotiated_alpn().unwrap_or(None).is_some_and(|protocol| protocol == b"h2")
}

pub(crate) struct RecordingIo<S> {
    inner: S,
    error_kind: RecordedErrorKind,
}

// Some native TLS backends, notably Schannel, do not retain the underlying
// transport error in the returned TLS error chain. Recording it at the I/O
// boundary preserves transient error classification. A handshake failure
// without a recorded I/O error is treated as nonretryable, as for TLS alerts
// and certificate or protocol validation failures.

impl<S: Read + Unpin> Read for RecordingIo<S> {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: ReadBufCursor<'_>) -> Poll<std::io::Result<()>> {
        let result = Pin::new(&mut self.inner).poll_read(cx, buf);
        // #[gamma::skip(call_result.default, tag = "equivalent", reason = "record_error_kind returns unit; default_after preserves its error recording and returns the same ()")]
        record_error_kind(&self.error_kind, &result);
        result
    }
}

impl<S: Write + Unpin> Write for RecordingIo<S> {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<std::io::Result<usize>> {
        let result = Pin::new(&mut self.inner).poll_write(cx, buf);
        // #[gamma::skip(call_result.default, tag = "equivalent", reason = "record_error_kind returns unit; default_after preserves its error recording and returns the same ()")]
        record_error_kind(&self.error_kind, &result);
        result
    }

    #[cfg_attr(coverage_nightly, coverage(off))]
    fn poll_write_vectored(mut self: Pin<&mut Self>, cx: &mut Context<'_>, bufs: &[IoSlice<'_>]) -> Poll<std::io::Result<usize>> {
        let result = Pin::new(&mut self.inner).poll_write_vectored(cx, bufs);
        // #[gamma::skip(call_result.default, tag = "equivalent", reason = "record_error_kind returns unit; default_after preserves its error recording and returns the same ()")]
        record_error_kind(&self.error_kind, &result);
        result
    }

    #[cfg_attr(coverage_nightly, coverage(off))]
    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }

    #[cfg_attr(coverage_nightly, coverage(off))]
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        let result = Pin::new(&mut self.inner).poll_flush(cx);
        // #[gamma::skip(call_result.default, tag = "equivalent", reason = "record_error_kind returns unit; default_after preserves its error recording and returns the same ()")]
        record_error_kind(&self.error_kind, &result);
        result
    }

    #[cfg_attr(coverage_nightly, coverage(off))]
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        let result = Pin::new(&mut self.inner).poll_shutdown(cx);
        // #[gamma::skip(call_result.default, tag = "equivalent", reason = "record_error_kind returns unit; default_after preserves its error recording and returns the same ()")]
        record_error_kind(&self.error_kind, &result);
        result
    }
}

#[cfg_attr(coverage_nightly, coverage(off))]
impl<S: Connection> Connection for RecordingIo<S> {
    fn connected(&self) -> Connected {
        self.inner.connected()
    }
}

fn record_error_kind<T>(recorded: &RecordedErrorKind, result: &Poll<std::io::Result<T>>) {
    if let Poll::Ready(Err(error)) = result {
        *recorded
            .lock()
            .expect("handshake error recorder mutex must not be poisoned because recording does not execute user code") =
            Some(error.kind());
    }
}

pub(crate) struct NativeTlsConnector<C, S>
where
    C: Connect<S>,
    S: HyperIo,
{
    force_https: bool,
    http: HyperConnectorAdapter<C, S>,
    tls: tokio_native_tls::TlsConnector,
    backend: fetch_tls::NativeTlsBackend,
}

impl<C, S> NativeTlsConnector<C, S>
where
    C: Connect<S>,
    S: HyperIo,
{
    pub(super) fn new(backend: fetch_tls::NativeTlsBackend, connector: C, request_filter: &RequestFilter) -> Self {
        Self {
            force_https: matches!(request_filter, RequestFilter::Https),
            http: HyperConnectorAdapter::new(connector),
            tls: tokio_native_tls::TlsConnector::from(backend.connector().clone()),
            backend,
        }
    }
}

impl<C, S> Clone for NativeTlsConnector<C, S>
where
    C: Connect<S>,
    S: HyperIo,
{
    fn clone(&self) -> Self {
        Self {
            force_https: self.force_https,
            http: self.http.clone(),
            tls: self.tls.clone(),
            backend: self.backend.clone(),
        }
    }
}

impl<C, S> tower::Service<Uri> for NativeTlsConnector<C, S>
where
    C: Connect<S>,
    S: HyperIo + Unpin,
{
    type Response = NativeTlsStream<S>;
    type Error = BoxError;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send + 'static>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.http.poll_ready(cx).map(|result| result.map_err(Into::into))
    }

    fn call(&mut self, req: Uri) -> Self::Future {
        let is_https = match req.scheme_str() {
            Some("https") => true,
            Some("http") if !self.force_https => false,
            Some("http") => return error(HttpsRequired),
            Some(scheme) => return error(UnsupportedScheme(scheme.to_owned())),
            None => return error(MissingScheme),
        };

        let server_name = server_name(&self.backend, &req);
        let connecting = self.http.call(req);
        let tls = self.tls.clone();

        Box::pin(async move {
            let stream = connecting.await.map_err(|error| Box::new(error) as BoxError)?;
            if is_https {
                connect_https(tls, &server_name, stream).await
            } else {
                Ok(NativeTlsStream::Http(stream))
            }
        })
    }
}

// The scripted-peer test covers forwarding the selected server name in
// ClientHello. The duplex tests cover certificate validation with a
// connector-local root. Only the host's default trust store remains out of scope.
#[cfg_attr(coverage_nightly, coverage(off))]
async fn connect_https<S: HyperIo + Unpin>(
    tls: tokio_native_tls::TlsConnector,
    server_name: &str,
    stream: S,
) -> Result<NativeTlsStream<S>, BoxError> {
    let error_kind = Arc::new(Mutex::new(None));
    let recording = RecordingIo {
        inner: stream,
        error_kind: Arc::clone(&error_kind),
    };
    match tls.connect(server_name, TokioIo::new(recording)).await {
        Ok(stream) => Ok(wrap_https_stream(stream)),
        Err(error) => {
            let recovery = error_kind
                .lock()
                .expect("handshake error recorder mutex must not be poisoned because recording does not execute user code")
                .map_or_else(RecoveryInfo::never, RecoveryInfo::from);
            Err(Box::new(http_extensions::HttpError::other(
                error,
                recovery,
                crate::error_labels::LABEL_CONNECT,
            )))
        }
    }
}

#[cfg_attr(coverage_nightly, coverage(off))]
fn wrap_https_stream<S>(stream: tokio_native_tls::TlsStream<TokioIo<RecordingIo<S>>>) -> NativeTlsStream<S> {
    NativeTlsStream::Https(TokioIo::new(stream))
}

fn error<S: HyperIo>(message: impl Into<BoxError>) -> Pin<Box<dyn Future<Output = Result<NativeTlsStream<S>, BoxError>> + Send>> {
    let error = message.into();
    Box::pin(async move { Err(error) })
}

fn server_name(backend: &fetch_tls::NativeTlsBackend, destination: &Uri) -> String {
    let host = destination.host().unwrap_or("").trim_start_matches('[').trim_end_matches(']');
    destination
        .authority()
        .and_then(|authority| backend.server_name_for(authority))
        .unwrap_or(host)
        .to_owned()
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use anyspawn::Spawner;
    use bytes::Bytes;
    use fetch_options::TransportOptions;
    use http::{Method, StatusCode, Version};
    use http_extensions::{HttpBodyBuilder, HttpRequestBuilder};
    use layered::Service as _;
    use observed::Sink;
    use rcgen::{CertificateParams, KeyPair, PKCS_RSA_SHA256};
    use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
    use seatbelt::{Recovery, RecoveryKind};
    use templated_uri::BaseUri;
    use tick::Clock;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _, DuplexStream, duplex};
    use tower::Service as _;

    use super::*;
    use crate::HyperTransportBuilder;
    use crate::testing::{FakeConnector, FakeStream, TestError, run_async};
    use crate::tls::connector::TlsConnector;

    struct ErrorIo(bool);

    impl hyper::rt::Read for ErrorIo {
        fn poll_read(self: Pin<&mut Self>, _: &mut Context<'_>, _: ReadBufCursor<'_>) -> Poll<std::io::Result<()>> {
            Poll::Ready(Err(std::io::Error::from(std::io::ErrorKind::ConnectionReset)))
        }
    }

    impl hyper::rt::Write for ErrorIo {
        fn poll_write(self: Pin<&mut Self>, _: &mut Context<'_>, _: &[u8]) -> Poll<std::io::Result<usize>> {
            Poll::Ready(Err(std::io::Error::from(std::io::ErrorKind::BrokenPipe)))
        }

        fn poll_write_vectored(self: Pin<&mut Self>, _: &mut Context<'_>, _: &[IoSlice<'_>]) -> Poll<std::io::Result<usize>> {
            Poll::Ready(Err(std::io::Error::from(std::io::ErrorKind::ConnectionAborted)))
        }

        fn is_write_vectored(&self) -> bool {
            self.0
        }

        fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            Poll::Ready(Err(std::io::Error::from(std::io::ErrorKind::TimedOut)))
        }

        fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            Poll::Ready(Err(std::io::Error::from(std::io::ErrorKind::NotConnected)))
        }
    }

    #[test]
    fn native_io_capabilities_and_error_kinds_are_forwarded() {
        let mut cx = Context::from_waker(std::task::Waker::noop());
        for vectored in [false, true] {
            let recorded = Arc::new(Mutex::new(None));
            let mut io = RecordingIo {
                inner: ErrorIo(vectored),
                error_kind: Arc::clone(&recorded),
            };
            assert_eq!(hyper::rt::Write::is_write_vectored(&io), vectored);
            assert!(hyper::rt::Write::poll_write_vectored(Pin::new(&mut io), &mut cx, &[IoSlice::new(b"x")]).is_ready());
            assert_eq!(*recorded.lock().unwrap(), Some(std::io::ErrorKind::ConnectionAborted));
            *recorded.lock().unwrap() = None;
            assert!(hyper::rt::Write::poll_flush(Pin::new(&mut io), &mut cx).is_ready());
            assert_eq!(*recorded.lock().unwrap(), Some(std::io::ErrorKind::TimedOut));
            *recorded.lock().unwrap() = None;
            assert!(hyper::rt::Write::poll_shutdown(Pin::new(&mut io), &mut cx).is_ready());
            assert_eq!(*recorded.lock().unwrap(), Some(std::io::ErrorKind::NotConnected));
            let stream = NativeTlsStream::Http(ErrorIo(vectored));
            assert_eq!(hyper::rt::Write::is_write_vectored(&stream), vectored);
        }
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "native tests cover server-name overrides through native TLS; Miri retains stream forwarding"
    )]
    fn native_server_name_strips_ipv6_brackets() {
        let backend = native_tls_backend_config_with_override();
        assert_eq!(server_name(&backend, &"https://[::1]:8443/path".parse().unwrap()), "::1");
        assert_eq!(server_name(&backend, &"/path".parse().unwrap()), "");
    }

    fn native_tls_backend() -> fetch_tls::TlsBackend {
        native_tls::TlsConnector::new().unwrap().into()
    }

    fn native_tls_backend_config_with_override() -> fetch_tls::NativeTlsBackend {
        let options = fetch_tls::TlsOptions::builder_native_tls()
            .server_name_override("example.com", "expected.example.test")
            .build();
        let backend = fetch_tls::TlsBackendBuilder::new().build_backend(options).unwrap();
        let fetch_tls::TlsBackend::NativeTls(backend) = backend else {
            panic!("expected native TLS backend");
        };
        backend
    }

    fn native_tls_backend_with_override() -> fetch_tls::TlsBackend {
        fetch_tls::TlsBackend::NativeTls(native_tls_backend_config_with_override())
    }

    fn fake_connector() -> FakeConnector {
        FakeConnector::new_success(Bytes::new(), Clock::new_frozen())
    }

    struct DuplexTls {
        root: native_tls::Certificate,
        server_config: Arc<rustls::ServerConfig>,
    }

    fn run_tls_test(test: impl Future<Output = ()>) {
        testing::execute_or_terminate_process(|| {
            ::tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(test);
        });
    }

    impl DuplexTls {
        fn new(server_name: &str) -> Self {
            let leaf_key = KeyPair::generate_for(&PKCS_RSA_SHA256).unwrap();
            let leaf = CertificateParams::new([server_name.to_owned()])
                .unwrap()
                .self_signed(&leaf_key)
                .unwrap();
            let root = native_tls::Certificate::from_der(leaf.der()).unwrap();
            let private_key = PrivateKeyDer::from(PrivatePkcs8KeyDer::from(leaf_key.serialize_der()));
            let server_config = rustls::ServerConfig::builder_with_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_no_client_auth()
                .with_single_cert(vec![leaf.der().clone()], private_key)
                .unwrap();
            Self {
                root,
                server_config: Arc::new(server_config),
            }
        }

        fn backend(&self, endpoint: &str, server_name: &str, versions: &[Version]) -> fetch_tls::TlsBackend {
            let options = fetch_tls::TlsOptions::builder_native_tls()
                .root_certificate(self.root.clone())
                .server_name_override(endpoint, server_name)
                .supported_http_versions(versions)
                .build();
            fetch_tls::TlsBackendBuilder::new().build_backend(options).unwrap()
        }

        fn acceptor(&self, protocols: &[&str]) -> tokio_rustls::TlsAcceptor {
            let mut config = (*self.server_config).clone();
            config.alpn_protocols = protocols.iter().map(|protocol| protocol.as_bytes().to_vec()).collect();
            tokio_rustls::TlsAcceptor::from(Arc::new(config))
        }
    }

    struct ResetStream;

    impl hyper::rt::Read for ResetStream {
        fn poll_read(self: Pin<&mut Self>, _cx: &mut Context<'_>, _buf: ReadBufCursor<'_>) -> Poll<std::io::Result<()>> {
            Poll::Ready(Err(std::io::ErrorKind::ConnectionReset.into()))
        }
    }

    impl Write for ResetStream {
        fn poll_write(self: Pin<&mut Self>, _cx: &mut Context<'_>, buf: &[u8]) -> Poll<std::io::Result<usize>> {
            Poll::Ready(Ok(buf.len()))
        }

        fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            Poll::Ready(Ok(()))
        }

        fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    impl Connection for ResetStream {
        fn connected(&self) -> Connected {
            Connected::new()
        }
    }

    struct WriteResetStream;

    impl hyper::rt::Read for WriteResetStream {
        fn poll_read(self: Pin<&mut Self>, _cx: &mut Context<'_>, _buf: ReadBufCursor<'_>) -> Poll<std::io::Result<()>> {
            Poll::Pending
        }
    }

    impl Write for WriteResetStream {
        fn poll_write(self: Pin<&mut Self>, _cx: &mut Context<'_>, _buf: &[u8]) -> Poll<std::io::Result<usize>> {
            Poll::Ready(Err(std::io::ErrorKind::ConnectionReset.into()))
        }

        fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            Poll::Ready(Ok(()))
        }

        fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    impl Connection for WriteResetStream {
        fn connected(&self) -> Connected {
            Connected::new()
        }
    }

    #[derive(Clone)]
    struct ResetConnector;

    impl layered::Service<BaseUri> for ResetConnector {
        type Out = http_extensions::Result<ResetStream>;

        async fn execute(&self, _input: BaseUri) -> Self::Out {
            Ok(ResetStream)
        }
    }

    #[derive(Clone)]
    struct WriteResetConnector;

    impl layered::Service<BaseUri> for WriteResetConnector {
        type Out = http_extensions::Result<WriteResetStream>;

        async fn execute(&self, _input: BaseUri) -> Self::Out {
            Ok(WriteResetStream)
        }
    }

    /// Adapts an in-memory Tokio stream to the hyper I/O traits.
    struct DuplexIo(TokioIo<DuplexStream>);

    impl hyper::rt::Read for DuplexIo {
        fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: ReadBufCursor<'_>) -> Poll<std::io::Result<()>> {
            Pin::new(&mut self.0).poll_read(cx, buf)
        }
    }

    impl hyper::rt::Write for DuplexIo {
        fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<std::io::Result<usize>> {
            Pin::new(&mut self.0).poll_write(cx, buf)
        }

        fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            Pin::new(&mut self.0).poll_flush(cx)
        }

        fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            Pin::new(&mut self.0).poll_shutdown(cx)
        }
    }

    impl Connection for DuplexIo {
        fn connected(&self) -> Connected {
            Connected::new()
        }
    }

    /// Supplies an already connected stream for one connection across all clones.
    ///
    /// Clones share the one-shot stream slot, which `Mutex` protects, and record
    /// the destination in a separate mutex because each test attempts one connection.
    #[derive(Clone)]
    struct RecordingDuplexConnector {
        /// Holds the one shared stream that the first connection attempt takes.
        stream: Arc<Mutex<Option<DuplexIo>>>,
        /// Records the destination for the test's single connection attempt.
        destination: Arc<Mutex<Option<BaseUri>>>,
    }

    impl RecordingDuplexConnector {
        fn new(stream: DuplexStream, destination: Arc<Mutex<Option<BaseUri>>>) -> Self {
            Self {
                stream: Arc::new(Mutex::new(Some(DuplexIo(TokioIo::new(stream))))),
                destination,
            }
        }
    }

    impl layered::Service<BaseUri> for RecordingDuplexConnector {
        type Out = http_extensions::Result<DuplexIo>;

        async fn execute(&self, input: BaseUri) -> Self::Out {
            *self.destination.lock().unwrap() = Some(input);
            let stream = self.stream.lock().unwrap().take();
            Ok(stream.expect("the test connector supplies one connection"))
        }
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "native TLS backend construction invokes platform TLS FFI, such as Windows CertOpenStore, which Miri does not support; native TLS tests retain backend selection"
    )]
    fn new_creates_native_variant() {
        let connector: TlsConnector<FakeConnector, FakeStream> =
            TlsConnector::new(native_tls_backend(), fake_connector(), RequestFilter::Https, &[Version::HTTP_11]);
        assert!(matches!(connector, TlsConnector::NativeTls(_)));
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "native TLS backend construction invokes platform TLS FFI, such as Windows CertOpenStore, which Miri does not support; native TLS tests retain server-name override coverage"
    )]
    fn server_name_uses_override_without_changing_destination() {
        let destination = Uri::from_static("https://example.com:8443/");
        let server_name = server_name(&native_tls_backend_config_with_override(), &destination);

        assert_eq!(server_name, "expected.example.test");
        assert_eq!(destination.authority().unwrap().as_str(), "example.com:8443");
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "native TLS backend construction invokes platform TLS FFI, such as Windows CertOpenStore, which Miri does not support; native TLS tests retain destination fallback coverage"
    )]
    fn server_name_falls_back_to_destination_host() {
        let destination = Uri::from_static("https://other.example.com:8443/");
        let server_name = server_name(&native_tls_backend_config_with_override(), &destination);

        assert_eq!(server_name, "other.example.com");
    }

    #[test]
    fn scheme_errors_have_stable_messages() {
        assert_eq!(UnsupportedScheme("ftp".to_owned()).to_string(), "unsupported URI scheme: ftp");
        assert_eq!(MissingScheme.to_string(), "URI scheme is required");
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "native TLS backend construction invokes platform TLS FFI, such as Windows CertOpenStore, which Miri does not support; native TLS tests retain cloning coverage"
    )]
    fn clone_preserves_native_variant_with_override() {
        let connector: TlsConnector<FakeConnector, FakeStream> = TlsConnector::new(
            native_tls_backend_with_override(),
            fake_connector(),
            RequestFilter::Https,
            &[Version::HTTP_11],
        );
        let clone = connector.clone();
        assert!(matches!(connector, TlsConnector::NativeTls(_)));
        assert!(matches!(clone, TlsConnector::NativeTls(_)));
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "native TLS backend construction invokes platform TLS FFI, such as Windows CertOpenStore, which Miri does not support; native TLS tests retain plaintext passthrough coverage"
    )]
    fn plain_http_returns_stream_when_allowed() {
        run_async(async {
            let connector: TlsConnector<FakeConnector, FakeStream> = TlsConnector::new(
                native_tls_backend(),
                fake_connector(),
                RequestFilter::HttpAndHttps,
                &[Version::HTTP_11],
            );

            connector
                .execute(templated_uri::BaseUri::from_static("http://example.com"))
                .await
                .unwrap();
        });
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "native TLS backend construction invokes platform TLS FFI, such as Windows CertOpenStore, which Miri does not support; native TLS tests retain scheme rejection coverage"
    )]
    fn unsupported_scheme_is_rejected() {
        run_async(async {
            let connector: TlsConnector<FakeConnector, FakeStream> = TlsConnector::new(
                native_tls_backend_with_override(),
                fake_connector(),
                RequestFilter::HttpAndHttps,
                &[Version::HTTP_11],
            );

            let Err(error) = connector.execute(templated_uri::BaseUri::from_static("ftp://example.com")).await else {
                panic!("unsupported scheme should be rejected");
            };

            // Intentional implementation-detail check: verify the TLS layer does not discard the native scheme error.
            let mut current = Some(&error as &(dyn std::error::Error + 'static));
            let mut found = false;
            while let Some(source) = current {
                if let Some(unsupported) = source.downcast_ref::<UnsupportedScheme>() {
                    assert_eq!(unsupported.0, "ftp");
                    found = true;
                    break;
                }
                current = source.source();
            }
            assert!(found, "the unsupported native TLS scheme must remain in the source chain");
        });
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "native TLS backend construction invokes platform TLS FFI, such as Windows CertOpenStore, which Miri does not support; native TLS tests retain HTTPS filtering coverage"
    )]
    fn http_is_rejected_when_https_is_required() {
        run_async(async {
            let mut connector = NativeTlsConnector::new(native_tls_backend_config_with_override(), fake_connector(), &RequestFilter::Https);

            let Err(error) = connector.call(Uri::from_static("http://example.com")).await else {
                panic!("plain HTTP should be rejected");
            };

            assert!(error.downcast_ref::<HttpsRequired>().is_some(), "got: {error}");
            assert!(!error.to_string().is_empty());
        });
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "native TLS backend construction invokes platform TLS FFI, such as Windows CertOpenStore, which Miri does not support; native TLS tests retain missing-scheme rejection coverage"
    )]
    fn missing_scheme_is_rejected() {
        run_async(async {
            let mut connector = NativeTlsConnector::new(
                native_tls_backend_config_with_override(),
                fake_connector(),
                &RequestFilter::HttpAndHttps,
            );

            let Err(error) = connector.call(Uri::from_static("/relative")).await else {
                panic!("missing scheme should be rejected");
            };

            assert!(error.downcast_ref::<MissingScheme>().is_some(), "got: {error}");
        });
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "native TLS handshake calls Windows platform cryptography and certificate FFI; native TLS tests cover ClientHello overrides"
    )]
    fn override_reaches_client_hello_without_changing_destination() {
        run_tls_test(async {
            let endpoint = "localhost:8443";
            let expected_server_name = "expected.example.test";
            let destination = Arc::new(Mutex::new(None));
            let (client, server) = duplex(64 * 1024);
            let tcp_connector = RecordingDuplexConnector::new(client, Arc::clone(&destination));
            let options = fetch_tls::TlsOptions::builder_native_tls()
                .server_name_override(endpoint, expected_server_name)
                .build();
            let backend = fetch_tls::TlsBackendBuilder::new().build_backend(options).unwrap();
            let fetch_tls::TlsBackend::NativeTls(backend) = backend else {
                panic!("expected native TLS backend");
            };
            let mut connector = NativeTlsConnector::new(backend, tcp_connector, &RequestFilter::Https);
            let request = Uri::builder()
                .scheme("https")
                .authority(endpoint)
                .path_and_query("/original-path/")
                .build()
                .unwrap();
            let request_authority = request.authority().unwrap().clone();

            let peer = tokio::spawn(async move {
                let start = tokio_rustls::LazyConfigAcceptor::new(rustls::server::Acceptor::default(), server)
                    .await
                    .unwrap();
                let server_name = start
                    .client_hello()
                    .server_name()
                    .expect("ClientHello should contain an SNI server name")
                    .to_owned();
                drop(start);
                server_name
            });

            let Err(error) = connector.call(request).await else {
                panic!("scripted TLS peer should fail after reading ClientHello");
            };

            assert_eq!(peer.await.unwrap(), expected_server_name);
            assert_eq!(destination.lock().unwrap().as_ref().unwrap().authority(), &request_authority);
            assert_eq!(
                error.downcast_ref::<http_extensions::HttpError>().unwrap().recovery().kind(),
                RecoveryKind::Never
            );
        });
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "native TLS handshake calls Windows platform cryptography FFI; native TLS tests cover connection-reset recovery"
    )]
    fn handshake_connection_reset_is_retryable() {
        run_async(async {
            let fetch_tls::TlsBackend::NativeTls(backend) = native_tls_backend() else {
                panic!("expected native TLS backend");
            };
            let mut connector = NativeTlsConnector::new(backend, ResetConnector, &RequestFilter::Https);

            let Err(error) = connector.call(Uri::from_static("https://example.com/")).await else {
                panic!("connection reset should fail the handshake");
            };

            assert_eq!(
                error.downcast_ref::<http_extensions::HttpError>().unwrap().recovery().kind(),
                RecoveryKind::Retry
            );
        });
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "native TLS handshake calls Windows platform cryptography FFI; native TLS tests cover write-reset recovery"
    )]
    fn handshake_write_reset_is_retryable_without_stalling() {
        run_tls_test(async {
            let fetch_tls::TlsBackend::NativeTls(backend) = native_tls_backend() else {
                panic!("expected native TLS backend");
            };
            let mut connector = NativeTlsConnector::new(backend, WriteResetConnector, &RequestFilter::Https);

            let result = connector.call(Uri::from_static("https://example.com/")).await;
            let Err(error) = result else {
                panic!("connection reset should fail the handshake");
            };

            assert_eq!(
                error.downcast_ref::<http_extensions::HttpError>().unwrap().recovery().kind(),
                RecoveryKind::Retry
            );
        });
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "native TLS handshake calls Windows certificate and cryptography FFI; native TLS tests cover successful negotiation"
    )]
    fn matching_override_succeeds_and_preserves_http_authority() {
        run_tls_test(async {
            let expected_server_name = "expected.example.test";
            let server = DuplexTls::new(expected_server_name);
            let endpoint = "localhost:8443";
            let observed_host = Arc::new(Mutex::new(None));
            let host_capture = Arc::clone(&observed_host);
            let acceptor = server.acceptor(&["http/1.1"]);
            let (client, server_stream) = duplex(64 * 1024);
            let peer = tokio::spawn(async move {
                let mut stream = acceptor.accept(server_stream).await.unwrap();
                let mut request = Vec::new();
                let mut buffer = [0_u8; 1024];
                while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                    let read = stream.read(&mut buffer).await.unwrap();
                    assert_ne!(read, 0);
                    request.extend_from_slice(&buffer[..read]);
                }
                let request = String::from_utf8(request).unwrap();
                let host = request
                    .lines()
                    .find_map(|line| line.strip_prefix("host: ").or_else(|| line.strip_prefix("Host: ")))
                    .unwrap()
                    .trim()
                    .to_owned();
                *host_capture.lock().unwrap() = Some(host);
                stream
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                    .await
                    .unwrap();
            });
            let destination = Arc::new(Mutex::new(None));
            let connector = RecordingDuplexConnector::new(client, Arc::clone(&destination));
            let mut transport_options = TransportOptions::default();
            transport_options.supported_http_versions = vec![Version::HTTP_11];
            let handler = HyperTransportBuilder::new(
                connector,
                Spawner::new_tokio(None),
                Clock::new_frozen(),
                HttpBodyBuilder::new_fake(),
                transport_options,
                Sink::noop(),
            )
            .build(server.backend(endpoint, expected_server_name, &[Version::HTTP_11]));
            let body_builder = HttpBodyBuilder::new_fake();
            let request = HttpRequestBuilder::new(&body_builder)
                .method(Method::GET)
                .uri(format!("https://{endpoint}/hello"))
                .build()
                .unwrap();

            let response = handler.execute(request).await.unwrap();
            peer.await.unwrap();

            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(observed_host.lock().unwrap().as_deref(), Some(endpoint));
            assert_eq!(destination.lock().unwrap().as_ref().unwrap().authority().as_str(), endpoint);
        });
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "native TLS handshake calls Windows certificate-validation FFI; native TLS tests cover mismatched overrides"
    )]
    fn mismatched_override_fails_certificate_validation() {
        run_tls_test(async {
            let server = DuplexTls::new("expected.example.test");
            let endpoint = "localhost:8443";
            let acceptor = server.acceptor(&["http/1.1"]);
            let (client, server_stream) = duplex(64 * 1024);
            let peer = tokio::spawn(async move {
                let _ = acceptor.accept(server_stream).await;
            });
            let connector = RecordingDuplexConnector::new(client, Arc::new(Mutex::new(None)));
            let fetch_tls::TlsBackend::NativeTls(backend) = server.backend(endpoint, "wrong.example.test", &[Version::HTTP_11]) else {
                panic!("expected native TLS backend");
            };
            let mut connector = NativeTlsConnector::new(backend, connector, &RequestFilter::Https);

            let Err(error) = connector
                .call(Uri::from_maybe_shared(format!("https://{endpoint}/")).unwrap())
                .await
            else {
                panic!("mismatched override must fail certificate validation");
            };
            peer.await.unwrap();

            assert_eq!(
                error.downcast_ref::<http_extensions::HttpError>().unwrap().recovery().kind(),
                RecoveryKind::Never
            );
        });
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "native TLS handshake calls Windows certificate and cryptography FFI; native TLS tests cover HTTP/2 negotiation"
    )]
    fn successful_h2_negotiation_sets_connection_metadata() {
        run_tls_test(async {
            let expected_server_name = "expected.example.test";
            let server = DuplexTls::new(expected_server_name);
            let endpoint = "localhost:443";
            let acceptor = server.acceptor(&["h2"]);
            let (client, server_stream) = duplex(64 * 1024);
            let peer = tokio::spawn(async move { acceptor.accept(server_stream).await.unwrap() });
            let connector = RecordingDuplexConnector::new(client, Arc::new(Mutex::new(None)));
            let fetch_tls::TlsBackend::NativeTls(backend) = server.backend(endpoint, expected_server_name, &[Version::HTTP_2]) else {
                panic!("expected native TLS backend");
            };
            let mut connector = NativeTlsConnector::new(backend, connector, &RequestFilter::Https);

            let stream = connector
                .call(Uri::from_maybe_shared(format!("https://{endpoint}/")).unwrap())
                .await
                .unwrap();

            assert!(stream.connected().is_negotiated_h2());
            let _peer_stream = peer.await.unwrap();
        });
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "native TLS backend construction invokes platform TLS FFI, such as Windows CertOpenStore, which Miri does not support; native TLS tests retain connector error coverage"
    )]
    fn connector_error_propagates() {
        run_async(async {
            let clock = tick::ClockControl::new().auto_advance_timers(true).to_clock();
            let connector = FakeConnector::new_connect_failure(TestError::new("fail"), clock);
            let connector: TlsConnector<FakeConnector, FakeStream> =
                TlsConnector::new(native_tls_backend(), connector, RequestFilter::HttpAndHttps, &[Version::HTTP_11]);

            let Err(error) = connector.execute(templated_uri::BaseUri::from_static("http://example.com")).await else {
                panic!("connector error should propagate");
            };

            assert!(error.to_string().contains("fail"), "got: {error}");
        });
    }
}
