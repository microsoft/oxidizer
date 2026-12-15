// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Exercises `MioConnector`, `MioConnectorOptions`, and `MioStream` against
//! loopback sockets and TLS backends.

#![allow(clippy::unwrap_used, reason = "test code")]

testing_aids::init_tracing!();

use std::error::Error;
use std::future::poll_fn;
use std::io::{self, IoSlice, Read as _, Write as _};
use std::net::{SocketAddr, TcpListener, TcpStream, ToSocketAddrs as _};
use std::panic::{RefUnwindSafe, UnwindSafe};
use std::pin::Pin;
use std::sync::{Arc, mpsc};
use std::task::{Context as TaskContext, Poll, Wake, Waker};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyspawn::Spawner;
use arty::task::Context;
use arty_io_core::{Cycle, Driver as _, DriverOptions, DriverRole, IoContext};
use arty_mio::{MioContext, MioOptions, RegistrationClosed};
use fetch_hyper::{HyperIo, HyperTransportBuilder};
use fetch_mio::{MioConnector, MioConnectorOptions, MioStream};
use fetch_options::{RequestFilter, SocketOptions, TransportOptions};
use fetch_tls::TlsBackend;
use http::StatusCode;
use http_extensions::{HttpBodyBuilder, HttpRequestBuilder};
use hyper::rt::{Read as _, ReadBuf, Write as _};
use layered::Service as _;
use observed::Sink;
use ohno::Labeled as _;
use rcgen::{CertificateParams, KeyPair, PKCS_RSA_SHA256};
use seatbelt::{Recovery as _, RecoveryKind};
use socket2::{Domain, Socket, Type};
use static_assertions::{assert_impl_all, assert_not_impl_any};
use templated_uri::BaseUri;
use thread_aware::{ThreadAware, ThreadBuilder};
use tick::FutureExt as _;

assert_impl_all!(MioConnector: Clone, Send, Sync);
assert_impl_all!(MioConnectorOptions: Clone, Send, Sync, Unpin, UnwindSafe, RefUnwindSafe);
assert_impl_all!(MioStream: Send, Unpin, HyperIo);
assert_impl_all!(MioStream: UnwindSafe, RefUnwindSafe);
assert_impl_all!(MioOptions: Clone, Send, Sync, Default);
// The connector retains Arty's scheduler, whose externally coordinated runtime
// state does not promise a consistent observable state across unwind.
assert_not_impl_any!(MioConnector: UnwindSafe, RefUnwindSafe);
assert_not_impl_any!(MioConnector: ThreadAware);
assert_not_impl_any!(MioConnectorOptions: Copy);
assert_not_impl_any!(MioOptions: Copy);
assert_not_impl_any!(MioStream: ThreadAware);

/// Gives loopback I/O and readiness notifications ample time to complete.
const LOOPBACK_TIMEOUT: Duration = Duration::from_secs(5);

#[arty::test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
async fn connector_rejects_unsupported_scheme(context: Context) {
    let error = connector(&context, SocketOptions::default())
        .execute(BaseUri::from_static("ftp://127.0.0.1:21"))
        .await
        .unwrap_err();

    assert_eq!(error.label().as_str(), "scheme_not_allowed");
    assert_eq!(error.recovery().kind(), RecoveryKind::Never);
    assert!(error.to_string().contains("ftp"));
}

#[arty::test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
async fn connector_accepts_http_loopback(context: Context) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        drop(stream);
    });

    let stream = connector(&context, SocketOptions::default())
        .execute(format!("http://127.0.0.1:{port}/").parse().unwrap())
        .await
        .unwrap();
    drop(stream);
    server.join().unwrap();
}

#[arty::test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
async fn refused_loopback_connection_completes_with_failure(context: Context) {
    let socket = Socket::new(Domain::IPV4, Type::STREAM, None).unwrap();
    socket.bind(&SocketAddr::from(([127, 0, 0, 1], 0)).into()).unwrap();
    let address = socket.local_addr().unwrap().as_socket().unwrap();

    let error = connector(&context, SocketOptions::default())
        .execute(format!("http://{address}/").parse().unwrap())
        .await
        .unwrap_err();

    assert_eq!(error.label().as_str(), "connect");
    assert_eq!(error.recovery().kind(), RecoveryKind::Retry);
    assert!(error_chain_contains_io_kind(&error, io::ErrorKind::ConnectionRefused));
}

#[arty::test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
async fn configured_loopback_connection_completes(context: Context) {
    let socket = SocketOptions::default().no_delay(true);
    let (stream, peer) = connect_loopback(&context, socket).await;

    drop((stream, peer));
}

#[arty::test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
async fn connector_resolves_localhost_hostname(context: Context) {
    assert!(("localhost", 0).to_socket_addrs().unwrap().next().is_some());
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        drop(stream);
    });

    let stream = connector(&context, SocketOptions::default())
        .execute(format!("http://localhost:{port}/").parse().unwrap())
        .await
        .unwrap();
    drop(stream);
    server.join().unwrap();
}

#[arty::test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
async fn hyper_transport_accepts_mio_stream_with_native_tls_path(context: Context) {
    let (port, certificate, server) = tls_server();
    let mut builder = native_tls::TlsConnector::builder();
    builder.add_root_certificate(native_tls::Certificate::from_der(certificate.as_ref()).unwrap());
    let response = request(&context, format!("https://127.0.0.1:{port}/"), builder.build().unwrap().into()).await;

    assert_eq!(response.status(), StatusCode::OK);
    server.join().unwrap();
}

#[arty::test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
async fn hyper_transport_accepts_mio_stream_with_rustls_path(context: Context) {
    let (port, certificate, server) = tls_server();
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let mut roots = rustls::RootCertStore::empty();
    roots.add(certificate).unwrap();
    let tls: TlsBackend = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth()
        .into();
    let response = request(&context, format!("https://127.0.0.1:{port}/"), tls).await;

    assert_eq!(response.status(), StatusCode::OK);
    server.join().unwrap();
}

#[arty::test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
async fn read_rearms_readiness_after_draining_socket(context: Context) {
    let (mut stream, mut peer) = connect_loopback(&context, SocketOptions::default()).await;
    let (wake_sender, wake_receiver) = mpsc::channel();

    // The wait must observe a real notification before retrying the read. An
    // eager retry could consume new data without proving that the stream
    // schedules an async consumer after an empty read. Repeating the complete
    // empty-read, wake, and read cycle verifies that readiness is re-armed after
    // the first byte is drained.
    for expected in b"ab".iter().copied() {
        poll_fn(|cx| {
            let waker = Waker::from(Arc::new(WakeForwarder {
                sender: wake_sender.clone(),
                inner: cx.waker().clone(),
            }));
            let mut bytes = [0];
            let mut bytes = ReadBuf::new(&mut bytes);
            assert!(
                Pin::new(&mut stream)
                    .poll_read(&mut TaskContext::from_waker(&waker), bytes.unfilled())
                    .is_pending()
            );
            Poll::Ready(())
        })
        .await;

        peer.write_all(&[expected]).unwrap();
        poll_fn(|_| match wake_receiver.try_recv() {
            Ok(()) => Poll::Ready(()),
            Err(mpsc::TryRecvError::Empty) => Poll::Pending,
            Err(mpsc::TryRecvError::Disconnected) => panic!("wake sender disconnected"),
        })
        .timeout(context.clock(), LOOPBACK_TIMEOUT)
        .await
        .unwrap();

        let mut bytes = [0];
        let mut bytes = ReadBuf::new(&mut bytes);
        Pin::new(&mut stream)
            .poll_read(&mut TaskContext::from_waker(Waker::noop()), bytes.unfilled())
            .unwrap_ready()
            .unwrap();
        assert_eq!(bytes.filled(), &[expected]);
    }
}

#[arty::test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
async fn mio_stream_supports_writes_shutdown_and_vectored_io(context: Context) {
    let (mut stream, mut peer) = connect_loopback(&context, SocketOptions::default()).await;

    assert!(Pin::new(&stream).is_write_vectored());

    let first_payload = b"first";
    let mut first_written = 0;
    poll_fn(|cx| {
        loop {
            match Pin::new(&mut stream).poll_write(cx, &first_payload[first_written..]) {
                Poll::Ready(Ok(length)) => {
                    assert!(length > 0, "a nonempty stream write must make progress");
                    first_written += length;
                    if first_written == first_payload.len() {
                        return Poll::Ready(Ok(()));
                    }
                }
                Poll::Ready(Err(error)) => return Poll::Ready(Err(error)),
                Poll::Pending => return Poll::Pending,
            }
        }
    })
    .await
    .unwrap();

    let second_payload = b"second-part";
    let split = b"second".len();
    let mut second_written = 0;
    poll_fn(|cx| {
        loop {
            let result = if second_written < split {
                let buffers = [
                    IoSlice::new(&second_payload[second_written..split]),
                    IoSlice::new(&second_payload[split..]),
                ];
                Pin::new(&mut stream).poll_write_vectored(cx, &buffers)
            } else {
                let buffers = [IoSlice::new(&second_payload[second_written..])];
                Pin::new(&mut stream).poll_write_vectored(cx, &buffers)
            };
            match result {
                Poll::Ready(Ok(length)) => {
                    assert!(length > 0, "a nonempty vectored stream write must make progress");
                    second_written += length;
                    if second_written == second_payload.len() {
                        return Poll::Ready(Ok(()));
                    }
                }
                Poll::Ready(Err(error)) => return Poll::Ready(Err(error)),
                Poll::Pending => return Poll::Pending,
            }
        }
    })
    .await
    .unwrap();

    Pin::new(&mut stream)
        .poll_shutdown(&mut TaskContext::from_waker(Waker::noop()))
        .unwrap_ready()
        .unwrap();
    let _ = Pin::new(&mut stream)
        .poll_write(&mut TaskContext::from_waker(Waker::noop()), b"x")
        .unwrap_ready()
        .unwrap_err();

    peer.set_read_timeout(Some(LOOPBACK_TIMEOUT)).unwrap();
    let mut received = Vec::new();
    peer.read_to_end(&mut received).unwrap();
    assert_eq!(received, b"firstsecond-part");

    peer.write_all(b"read").unwrap();
    let mut read = [0; 4];
    let mut read_length = 0;
    poll_fn(|cx| {
        loop {
            let mut read_buffer = ReadBuf::new(&mut read[read_length..]);
            match Pin::new(&mut stream).poll_read(cx, read_buffer.unfilled()) {
                Poll::Ready(Ok(())) => {
                    let length = read_buffer.filled().len();
                    assert!(length > 0, "a connected stream read must make progress");
                    read_length += length;
                    if read_length == read.len() {
                        return Poll::Ready(Ok(()));
                    }
                }
                Poll::Ready(Err(error)) => return Poll::Ready(Err(error)),
                Poll::Pending => return Poll::Pending,
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(&read, b"read");
}

#[arty::test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
async fn closed_registration_propagates_through_all_stream_operations(context: Context) {
    let (io, mut driver) = manual_driver();
    let connector = MioConnector::new(
        io,
        context.scheduler().clone(),
        context.clock().clone(),
        MioConnectorOptions::default(),
    );
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let mut connection = Box::pin(connector.execute(format!("http://{address}/").parse().unwrap()));
    let deadline = Instant::now() + LOOPBACK_TIMEOUT;
    // This test owns the primary driver instead of an Arty runtime. Drive it
    // after each pending poll so the OS can publish connection completion.
    let mut stream = poll_fn(|cx| {
        loop {
            match connection.as_mut().poll(cx) {
                Poll::Ready(result) => return Poll::Ready(result),
                Poll::Pending => {
                    let remaining = deadline
                        .checked_duration_since(Instant::now())
                        .expect("loopback connection did not complete before deadline");
                    let mut cycle = Cycle::new(remaining);
                    driver.execute_cycle(&mut cycle).unwrap();
                }
            }
        }
    })
    .await
    .unwrap();
    let (peer, _) = listener.accept().unwrap();
    driver.shutdown().unwrap();

    let mut bytes = [0; 1];
    let mut bytes = ReadBuf::new(&mut bytes);
    assert_closed_stream_error(
        &Pin::new(&mut stream)
            .poll_read(&mut TaskContext::from_waker(Waker::noop()), bytes.unfilled())
            .unwrap_ready()
            .unwrap_err(),
    );
    assert_closed_stream_error(
        &Pin::new(&mut stream)
            .poll_write(&mut TaskContext::from_waker(Waker::noop()), b"x")
            .unwrap_ready()
            .unwrap_err(),
    );
    assert_closed_stream_error(
        &Pin::new(&mut stream)
            .poll_write_vectored(&mut TaskContext::from_waker(Waker::noop()), &[IoSlice::new(b"x")])
            .unwrap_ready()
            .unwrap_err(),
    );
    assert_closed_stream_error(
        &Pin::new(&mut stream)
            .poll_shutdown(&mut TaskContext::from_waker(Waker::noop()))
            .unwrap_ready()
            .unwrap_err(),
    );
    drop(peer);
}

/// Executes one HTTP/1.1 request through `HyperTransportBuilder` with a
/// `MioConnector` and the supplied `TlsBackend`.
async fn request(context: &Context, uri: String, tls: TlsBackend) -> http_extensions::HttpResponse {
    let mut options = TransportOptions::default();
    options.request_filter = RequestFilter::HttpAndHttps;
    options.connect_timeout = LOOPBACK_TIMEOUT;
    options.supported_http_versions = vec![http::Version::HTTP_11];

    let handler = HyperTransportBuilder::new(
        connector(context, SocketOptions::default()),
        Spawner::new_arty(context.scheduler().clone()),
        context.clock().clone(),
        HttpBodyBuilder::new_fake(),
        options,
        Sink::noop(),
    )
    .build(tls);
    let request = HttpRequestBuilder::new(&HttpBodyBuilder::new_fake()).get(uri).build().unwrap();
    handler.execute(request).await.unwrap()
}

/// Creates a `MioConnector` on the test task's Arty worker with `SocketOptions`.
fn connector(context: &Context, socket: SocketOptions) -> MioConnector {
    MioConnector::new(
        context.io().context::<MioContext>(&MioOptions::default()),
        context.scheduler().clone(),
        context.clock().clone(),
        MioConnectorOptions::default().socket(socket),
    )
}

/// Starts the loopback TLS server shared by the `native-tls` and `rustls` paths.
///
/// The self-signed certificate identifies the loopback address, and the server
/// negotiates HTTP/1.1 through ALPN.
fn tls_server() -> (u16, rustls::pki_types::CertificateDer<'static>, JoinHandle<()>) {
    let key = KeyPair::generate_for(&PKCS_RSA_SHA256).unwrap();
    let certificate = CertificateParams::new(vec!["127.0.0.1".to_owned()])
        .unwrap()
        .self_signed(&key)
        .unwrap();
    let certificate_der = certificate.der().clone();
    let private_key = rustls::pki_types::PrivateKeyDer::Pkcs8(rustls::pki_types::PrivatePkcs8KeyDer::from(key.serialize_der()));
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let mut configuration = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![certificate_der.clone()], private_key)
        .unwrap();
    configuration.alpn_protocols = vec![b"http/1.1".to_vec()];

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let connection = rustls::ServerConnection::new(Arc::new(configuration)).unwrap();
        let mut stream = rustls::StreamOwned::new(connection, stream);
        let mut request = Vec::new();
        let mut buffer = [0; 1_024];
        while !request.windows(4).any(|window| window == b"\r\n\r\n") {
            let length = stream.read(&mut buffer).unwrap();
            assert_ne!(length, 0);
            request.extend_from_slice(&buffer[..length]);
        }
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nOK")
            .unwrap();
        stream.flush().unwrap();
    });
    (port, certificate_der, server)
}

/// Connects a `MioStream` to an accepted loopback peer.
async fn connect_loopback(context: &Context, socket: SocketOptions) -> (MioStream, TcpStream) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let stream = connector(context, socket)
        .execute(format!("http://{address}/").parse().unwrap())
        .await
        .unwrap();
    let (peer, _) = listener.accept().unwrap();
    (stream, peer)
}

/// Creates a `MioContext` and primary worker I/O driver for direct test control.
fn manual_driver() -> (MioContext, <MioContext as IoContext>::Driver) {
    let mut context = MioContext::new(MioOptions::default());
    let worker = ThreadBuilder::default().build(thread::current().id());
    context.relocate(None, &worker);
    let driver = context
        .driver(DriverOptions::new(worker, Waker::noop().clone(), DriverRole::Primary))
        .unwrap();
    (context, driver)
}

/// Checks the full `Error::source()` chain for an `io::ErrorKind`.
fn error_chain_contains_io_kind(mut error: &(dyn Error + 'static), expected: io::ErrorKind) -> bool {
    loop {
        if error.downcast_ref::<io::Error>().is_some_and(|error| error.kind() == expected) {
            return true;
        }
        let Some(source) = error.source() else {
            return false;
        };
        error = source;
    }
}

/// Verifies that the stream error is `BrokenPipe` and retains `RegistrationClosed`.
fn assert_closed_stream_error(error: &io::Error) {
    assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
    assert!(error.get_ref().unwrap().downcast_ref::<RegistrationClosed>().is_some());
}

/// Extracts a ready result from a direct stream poll.
trait PollReadyExt<T> {
    /// Returns the ready value and panics if the poll remains pending.
    fn unwrap_ready(self) -> T;
}

impl<T> PollReadyExt<T> for Poll<T> {
    #[expect(clippy::panic, reason = "test helper fails on unexpected Pending")]
    fn unwrap_ready(self) -> T {
        match self {
            Self::Ready(value) => value,
            Self::Pending => panic!("expected loopback stream poll to be ready"),
        }
    }
}

/// Records each readiness wake before forwarding it to the waiting task.
struct WakeForwarder {
    /// Sends a notification for each forwarded wake.
    sender: mpsc::Sender<()>,
    /// Delivers the forwarded wake to the waiting task.
    inner: Waker,
}

impl Wake for WakeForwarder {
    fn wake(self: Arc<Self>) {
        _ = self.sender.send(());
        self.inner.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        _ = self.sender.send(());
        self.inner.wake_by_ref();
    }
}
