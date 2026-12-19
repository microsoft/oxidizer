// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Exercises the public connector and stream behavior over loopback.

#![allow(
    clippy::unwrap_used,
    reason = "fixture setup, loopback connections, and teardown are test prerequisites whose unexpected failure should panic and fail the test immediately"
)]

testing_aids::init_tracing!();

use std::collections::HashSet;
use std::error::Error;
use std::future::poll_fn;
use std::io::{self, IoSlice, Read as _, Write as _};
use std::net::{SocketAddr, TcpListener, TcpStream, ToSocketAddrs as _};
use std::panic::{RefUnwindSafe, UnwindSafe};
use std::pin::Pin;
use std::sync::{Arc, Condvar, Mutex, PoisonError, mpsc};
use std::task::{Context as TaskContext, Poll, Wake, Waker};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use anyspawn::Spawner;
use arty::runtime::{Runtime, ThreadPool};
use arty::task::Context;
use arty_mio::{MioContext, MioOptions};
use fetch_hyper::{HyperIo, HyperTransportBuilder};
use fetch_mio::{MioConnector, MioConnectorOptions, MioStream};
use fetch_options::{RequestFilter, TransportOptions};
use fetch_tls::TlsBackend;
use http::{StatusCode, Version};
use http_extensions::{HttpBodyBuilder, HttpRequestBuilder, HttpResponse};
use hyper::rt::{Read as _, ReadBuf, Write as _};
use layered::Service as _;
use observed::Sink;
use observed_testing::{TEST_ID, test_emitter};
use ohno::Labeled as _;
use rcgen::{CertificateParams, KeyPair, PKCS_RSA_SHA256};
use seatbelt::{Recovery as _, RecoveryKind};
use socket2::{Domain, Socket, Type};
use static_assertions::{assert_impl_all, assert_not_impl_any};
use templated_uri::BaseUri;
use thread_aware::{ThreadAware, Unaware};
use tick::FutureExt as _;

assert_impl_all!(MioConnector: Clone, Send, Sync, Unpin, ThreadAware);
assert_impl_all!(MioConnectorOptions: Clone, Eq, PartialEq, Send, Sync, Unpin, UnwindSafe, RefUnwindSafe);
assert_impl_all!(MioStream: Send, Sync, Unpin, HyperIo);
assert_impl_all!(MioStream: UnwindSafe, RefUnwindSafe);
assert_impl_all!(MioOptions: Clone, Send, Sync, Default);
// The connector retains Arty's scheduler, whose externally coordinated runtime
// state does not promise a consistent observable state across unwind.
assert_not_impl_any!(MioConnector: UnwindSafe, RefUnwindSafe);
assert_not_impl_any!(MioConnectorOptions: Copy);
assert_not_impl_any!(MioOptions: Copy);
assert_not_impl_any!(MioStream: ThreadAware);

/// Bounds loopback fixture waits when a test cannot make further progress.
const LOOPBACK_TIMEOUT: Duration = Duration::from_secs(5);

/// Holds one Arty worker until the test releases it.
#[derive(Clone)]
struct SourceWorkerGate {
    /// Publishes entry and release so the worker cannot miss either transition.
    inner: Arc<(Mutex<SourceWorkerGateState>, Condvar)>,
}

/// Stores the source worker gate transitions.
#[derive(Default)]
struct SourceWorkerGateState {
    /// Records that the source worker reached the blocking wait.
    entered: bool,
    /// Permits the source worker to resume.
    released: bool,
}

/// Releases a blocked source worker when the owning test scope exits.
struct SourceWorkerGateRelease {
    /// Gate released during normal completion, panic, or timeout.
    gate: SourceWorkerGate,
}

impl SourceWorkerGate {
    /// Creates an initially closed gate.
    fn new() -> Self {
        Self {
            inner: Arc::new((Mutex::new(SourceWorkerGateState::default()), Condvar::new())),
        }
    }

    /// Waits for the source worker to enter and fail if it does not.
    fn wait_until_entered(&self, timeout: Duration) {
        let result = {
            let state = self.inner.0.lock().unwrap();
            let (_state, result) = self.inner.1.wait_timeout_while(state, timeout, |state| !state.entered).unwrap();
            result
        };
        assert!(!result.timed_out(), "source worker did not reach the gate before the deadline");
    }

    /// Blocks the source worker thread until the release guard is dropped.
    fn block(&self) {
        let mut state = self.inner.0.lock().unwrap();
        state.entered = true;
        self.inner.1.notify_all();

        while !state.released {
            state = self.inner.1.wait(state).unwrap();
        }
    }

    /// Creates the panic-safe release owner for this gate.
    fn release_guard(&self) -> SourceWorkerGateRelease {
        SourceWorkerGateRelease { gate: self.clone() }
    }

    /// Unblocks the source worker and wakes it if it is waiting.
    fn release(&self) {
        self.inner.0.lock().unwrap_or_else(PoisonError::into_inner).released = true;
        self.inner.1.notify_all();
    }
}

impl Drop for SourceWorkerGateRelease {
    fn drop(&mut self) {
        self.gate.release();
    }
}

/// Joins a loopback peer after releasing an `accept` blocked by a failed client.
struct LoopbackPeerGuard {
    /// Address used to release a peer blocked in `accept`.
    address: SocketAddr,
    /// Thread that owns the peer listener and exchange.
    server: Option<JoinHandle<()>>,
}

impl LoopbackPeerGuard {
    /// Retains a peer thread until cleanup or the end of the test.
    fn new(address: SocketAddr, server: JoinHandle<()>) -> Self {
        Self {
            address,
            server: Some(server),
        }
    }

    /// Joins a peer after the test completes its expected exchange.
    fn finish(mut self) {
        self.server.take().unwrap().join().unwrap();
    }
}

impl Drop for LoopbackPeerGuard {
    fn drop(&mut self) {
        let Some(server) = self.server.take() else {
            return;
        };

        // The failed-client path may leave the peer blocked before it accepts.
        // A loopback connection releases `accept`; the peer treats the immediate
        // close as a completed test cleanup path.
        let _ = TcpStream::connect(self.address);
        if let Err(payload) = server.join()
            && !std::thread::panicking()
        {
            std::panic::resume_unwind(payload);
        }
    }
}

/// Binds a listener on any available loopback address family.
fn bind_loopback() -> TcpListener {
    TcpListener::bind("127.0.0.1:0").or_else(|_| TcpListener::bind("[::1]:0")).unwrap()
}

/// Indicates whether the operating system cannot provide IPv6 networking.
fn is_ipv6_unavailable(error: &io::Error) -> bool {
    if matches!(error.kind(), io::ErrorKind::AddrNotAvailable | io::ErrorKind::Unsupported) {
        return true;
    }

    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    let raw = error.raw_os_error();
    #[cfg(windows)]
    if raw == Some(10047) {
        // Winsock2 `WSAEAFNOSUPPORT`.
        return true;
    }
    #[cfg(target_os = "linux")]
    if raw == Some(97) {
        // Linux `EAFNOSUPPORT` from errno.
        return true;
    }
    #[cfg(target_os = "macos")]
    if raw == Some(47) {
        // macOS/BSD `EAFNOSUPPORT` from errno.
        return true;
    }

    false
}

#[arty::test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
async fn connector_rejects_unsupported_scheme(context: Context) {
    let error = connector(&context, MioConnectorOptions::default())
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
    let listener = bind_loopback();
    let address = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        drop(stream);
    });

    let stream = connector(&context, MioConnectorOptions::default())
        .execute(format!("http://{address}/").parse().unwrap())
        .await
        .unwrap();
    drop(stream);
    server.join().unwrap();
}

#[arty::test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
async fn connector_accepts_http_ipv6_loopback(context: Context) {
    let listener = match TcpListener::bind("[::1]:0") {
        Ok(listener) => listener,
        Err(error) if is_ipv6_unavailable(&error) => return,
        Err(error) => panic!("failed to bind the IPv6 loopback address: {error}"),
    };
    let address = listener.local_addr().unwrap();
    let port = address.port();
    let peer = LoopbackPeerGuard::new(
        address,
        thread::spawn(move || {
            let (mut peer, _) = listener.accept().unwrap();
            peer.set_read_timeout(Some(LOOPBACK_TIMEOUT)).unwrap();
            peer.set_write_timeout(Some(LOOPBACK_TIMEOUT)).unwrap();

            let mut request = [0; 4];
            match peer.read_exact(&mut request) {
                Ok(()) => {}
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::UnexpectedEof
                    ) =>
                {
                    return;
                }
                Err(error) => panic!("failed to read IPv6 loopback request: {error}"),
            }
            assert_eq!(&request, b"ping");
            peer.write_all(b"pong").unwrap();
        }),
    );

    let mut stream = connector(&context, MioConnectorOptions::default())
        .execute(format!("http://[::1]:{port}/").parse().unwrap())
        .timeout(context.clock(), LOOPBACK_TIMEOUT)
        .await
        .expect("IPv6 loopback connection did not complete before the deadline")
        .unwrap();
    write_all(&mut stream, b"ping")
        .timeout(context.clock(), LOOPBACK_TIMEOUT)
        .await
        .expect("IPv6 loopback write did not complete before the deadline")
        .unwrap();
    let mut response = [0; 4];
    read_exact(&mut stream, &mut response)
        .timeout(context.clock(), LOOPBACK_TIMEOUT)
        .await
        .expect("IPv6 loopback read did not complete before the deadline")
        .unwrap();
    assert_eq!(&response, b"pong");

    drop(stream);
    peer.finish();
}

#[arty::test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
async fn refused_loopback_connection_completes_with_failure(context: Context) {
    let listener = bind_loopback();
    let loopback_address = listener.local_addr().unwrap();
    let domain = if loopback_address.is_ipv4() { Domain::IPV4 } else { Domain::IPV6 };
    let socket = Socket::new(domain, Type::STREAM, None).unwrap();
    // Keep the socket bound to reserve the ephemeral port, but unlistened so
    // the connection is refused.
    socket.bind(&SocketAddr::new(loopback_address.ip(), 0).into()).unwrap();
    let address = socket.local_addr().unwrap().as_socket().unwrap();

    let error = connector(&context, MioConnectorOptions::default())
        .execute(format!("http://{address}/").parse().unwrap())
        .timeout(context.clock(), LOOPBACK_TIMEOUT)
        .await
        .expect("refused loopback connection did not complete before the deadline")
        .unwrap_err();

    assert_eq!(error.label().as_str(), "connect");
    assert_eq!(error.recovery().kind(), RecoveryKind::Retry);
    assert!(error_chain_contains_io_kind(&error, io::ErrorKind::ConnectionRefused));
}

#[arty::test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
async fn configured_loopback_connection_completes(context: Context) {
    let options = MioConnectorOptions::default().receive_buffer_size(32_768).send_buffer_size(65_536);
    let (stream, peer) = connect_loopback(&context, options).await;

    drop((stream, peer));
}

#[arty::test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
async fn mio_stream_formats_with_debug(context: Context) {
    let (stream, peer) = connect_loopback(&context, MioConnectorOptions::default()).await;

    let debug = format!("{stream:?}");
    assert!(!debug.is_empty());

    drop((stream, peer));
}

#[arty::test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
async fn mio_connector_formats_with_debug(context: Context) {
    let options = MioConnectorOptions::default();
    let connector = connector(&context, options.clone());

    assert_eq!(format!("{connector:?}"), format!("MioConnector {{ options: {options:?}, .. }}"));
}

#[arty::test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
async fn connector_resolves_localhost_hostname(context: Context) {
    let mut addresses = ("localhost", 0).to_socket_addrs().unwrap().collect::<Vec<SocketAddr>>();
    assert!(!addresses.is_empty());
    addresses.sort_by_key(SocketAddr::is_ipv4);
    let mut seen = HashSet::new();
    addresses.retain(|address| seen.insert(address.ip()));

    let listener = addresses
        .iter()
        .find_map(|address| TcpListener::bind(SocketAddr::new(address.ip(), 0)).ok())
        .unwrap_or_else(|| panic!("localhost could not bind on any resolved address: {addresses:?}"));
    let address = listener.local_addr().unwrap();
    let port = address.port();
    let peer = LoopbackPeerGuard::new(
        address,
        thread::spawn(move || {
            let (mut peer, _) = listener.accept().unwrap();
            peer.set_read_timeout(Some(LOOPBACK_TIMEOUT)).unwrap();
            peer.set_write_timeout(Some(LOOPBACK_TIMEOUT)).unwrap();

            let mut request = [0; 4];
            match peer.read_exact(&mut request) {
                Ok(()) => {}
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::UnexpectedEof
                    ) =>
                {
                    return;
                }
                Err(error) => panic!("failed to read localhost loopback request: {error}"),
            }
            assert_eq!(&request, b"ping");
            peer.write_all(b"pong").unwrap();
        }),
    );

    let mut stream = connector(&context, MioConnectorOptions::default())
        .execute(format!("http://localhost:{port}/").parse().unwrap())
        .timeout(context.clock(), LOOPBACK_TIMEOUT)
        .await
        .expect("localhost loopback connection did not complete before the deadline")
        .unwrap();
    write_all(&mut stream, b"ping")
        .timeout(context.clock(), LOOPBACK_TIMEOUT)
        .await
        .expect("localhost loopback write did not complete before the deadline")
        .unwrap();
    let mut response = [0; 4];
    read_exact(&mut stream, &mut response)
        .timeout(context.clock(), LOOPBACK_TIMEOUT)
        .await
        .expect("localhost loopback read did not complete before the deadline")
        .unwrap();
    assert_eq!(&response, b"pong");

    drop(stream);
    peer.finish();
}

#[arty::test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
async fn hyper_transport_accepts_mio_stream_with_native_tls_path(context: Context) {
    let (address, certificate, server) = tls_server();
    let mut builder = native_tls::TlsConnector::builder();
    builder.add_root_certificate(native_tls::Certificate::from_der(certificate.as_ref()).unwrap());
    let response = request(&context, format!("https://{address}/"), builder.build().unwrap().into()).await;

    assert_eq!(response.status(), StatusCode::OK);
    server.join().unwrap();
}

#[arty::test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
async fn hyper_transport_accepts_mio_stream_with_rustls_path(context: Context) {
    let (address, certificate, server) = tls_server();
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let mut roots = rustls::RootCertStore::empty();
    roots.add(certificate).unwrap();
    let tls: TlsBackend = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth()
        .into();
    let response = request(&context, format!("https://{address}/"), tls).await;

    assert_eq!(response.status(), StatusCode::OK);
    server.join().unwrap();
}

#[arty::test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
async fn read_rearms_readiness_after_draining_socket(context: Context) {
    let (mut stream, mut peer) = connect_loopback(&context, MioConnectorOptions::default()).await;
    let (wake_sender, wake_receiver) = mpsc::channel();

    // The wait must observe a real notification before retrying the read. An
    // eager retry could consume new data without proving that the stream
    // schedules an async consumer after a pending read. Repeating the complete
    // pending-read, wake, and read cycle verifies that readiness is re-armed after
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
        read_exact(&mut stream, &mut bytes)
            .timeout(context.clock(), LOOPBACK_TIMEOUT)
            .await
            .expect("rearmed loopback read did not complete before the deadline")
            .unwrap();
        assert_eq!(bytes, [expected]);
    }
}

#[arty::test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
async fn mio_stream_supports_writes_shutdown_and_vectored_io(context: Context) {
    let (mut stream, mut peer) = connect_loopback(&context, MioConnectorOptions::default()).await;

    assert!(Pin::new(&stream).is_write_vectored());

    let first_payload = b"first";
    write_all(&mut stream, first_payload).await.unwrap();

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
    read_exact(&mut stream, &mut read).await.unwrap();
    assert_eq!(&read, b"read");
}

#[test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
fn closed_registration_propagates_through_operations_that_use_registration() {
    let runtime = Runtime::builder().thread_pool(ThreadPool::new().async_workers(1)).build().unwrap();
    let listener = bind_loopback();
    let address = listener.local_addr().unwrap();
    let (mut stream, peer) = runtime
        .scheduler()
        .block_on(async move |context| {
            let stream = connector(&context, MioConnectorOptions::default())
                .execute(format!("http://{address}/").parse().unwrap())
                .await
                .unwrap();
            let (peer, _) = listener.accept().unwrap();
            (stream, peer)
        })
        .unwrap();
    runtime.stop().unwrap();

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

#[test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
fn relocating_connector_to_another_worker_connects_over_loopback() {
    let runtime = Runtime::builder().thread_pool(ThreadPool::new().async_workers(2)).build().unwrap();
    let listener = bind_loopback();
    let address = listener.local_addr().unwrap();
    let (sink, processor) = test_emitter(TEST_ID);
    let (read_waiting_sender, read_waiting_receiver) = mpsc::channel();
    let peer = LoopbackPeerGuard::new(
        address,
        thread::spawn(move || {
            let (mut peer, _) = listener.accept().unwrap();
            peer.set_read_timeout(Some(LOOPBACK_TIMEOUT)).unwrap();
            peer.set_write_timeout(Some(LOOPBACK_TIMEOUT)).unwrap();
            let mut request = [0; 4];
            match peer.read_exact(&mut request) {
                Ok(()) => {}
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::UnexpectedEof
                    ) =>
                {
                    return;
                }
                Err(error) => panic!("failed to read relocated loopback request: {error}"),
            }
            assert_eq!(&request, b"ping");
            // The destination task registers a pending Mio read before it
            // permits this response, so receiving pong requires readiness from
            // the destination worker's driver.
            if read_waiting_receiver.recv_timeout(LOOPBACK_TIMEOUT).is_err() {
                return;
            }
            peer.write_all(b"pong").unwrap();
        }),
    );

    let (source, scheduler, connector, workers) = runtime
        .scheduler()
        .block_on(async move |context| {
            let connector = MioConnector::new(
                context
                    .io()
                    .context::<MioContext>(move || Ok(MioOptions::default().sink(sink)))
                    .unwrap(),
                context.scheduler().clone(),
                context.clock().clone(),
                MioConnectorOptions::default(),
            );
            (
                context.thread().id(),
                context.scheduler().clone(),
                connector,
                context.control().workers().collect::<Vec<_>>(),
            )
        })
        .unwrap();
    // Creating the connector requests Mio only on its source worker. The sole
    // startup event therefore establishes that the destination driver is still
    // uninitialized before relocation.
    assert_eq!(
        processor
            .events()
            .iter()
            .filter(|event| event.name() == "arty.mio.driver.started")
            .count(),
        1
    );

    let source_worker = workers.iter().find(|worker| worker.id() == source).unwrap().clone();
    let destination = workers.into_iter().find(|worker| worker.id() != source).unwrap();
    let destination_id = destination.id();
    let source_gate = SourceWorkerGate::new();
    let release_source = source_gate.release_guard();
    let source_blocker = scheduler.spawn_at(&source_worker, Unaware(source_gate.clone()), |Unaware(gate)| async move {
        gate.block();
    });
    source_gate.wait_until_entered(LOOPBACK_TIMEOUT);

    let (result_sender, result_receiver) = mpsc::channel();
    let destination_task = scheduler.spawn_at(
        &destination,
        (connector, address, Unaware(read_waiting_sender), Unaware(result_sender)),
        connect_relocated,
    );
    let relocated_result = result_receiver.recv_timeout(LOOPBACK_TIMEOUT);
    drop(release_source);
    let worker_id = relocated_result.expect("relocated loopback exchange did not complete before the deadline");

    let (source_result, destination_result) = runtime
        .scheduler()
        .block_on(async move |_| (source_blocker.await, destination_task.await))
        .unwrap();
    source_result.unwrap();
    assert_eq!(destination_result.unwrap(), worker_id);

    assert_eq!(worker_id, destination_id);
    // A second startup event proves relocation initialized the destination
    // worker's own Mio driver.
    assert_eq!(
        processor
            .events()
            .iter()
            .filter(|event| event.name() == "arty.mio.driver.started")
            .count(),
        2
    );
    peer.finish();
    runtime.stop().unwrap();
}

/// Writes a complete payload through an asynchronous stream poll loop.
async fn write_all(stream: &mut MioStream, payload: &[u8]) -> io::Result<()> {
    if payload.is_empty() {
        return Ok(());
    }

    let mut written = 0;
    poll_fn(|cx| {
        loop {
            match Pin::new(&mut *stream).poll_write(cx, &payload[written..]) {
                Poll::Ready(Ok(length)) => {
                    assert!(length > 0, "a nonempty stream write must make progress");
                    written += length;
                    if written == payload.len() {
                        return Poll::Ready(Ok(()));
                    }
                }
                Poll::Ready(Err(error)) => return Poll::Ready(Err(error)),
                Poll::Pending => return Poll::Pending,
            }
        }
    })
    .await
}

/// Fills a byte buffer through an asynchronous stream poll loop.
async fn read_exact(stream: &mut MioStream, buffer: &mut [u8]) -> io::Result<()> {
    if buffer.is_empty() {
        return Ok(());
    }

    let mut read = 0;
    poll_fn(|cx| {
        loop {
            let mut read_buffer = ReadBuf::new(&mut buffer[read..]);
            match Pin::new(&mut *stream).poll_read(cx, read_buffer.unfilled()) {
                Poll::Ready(Ok(())) => {
                    let length = read_buffer.filled().len();
                    assert!(length > 0, "a connected stream read must make progress");
                    read += length;
                    if read == buffer.len() {
                        return Poll::Ready(Ok(()));
                    }
                }
                Poll::Ready(Err(error)) => return Poll::Ready(Err(error)),
                Poll::Pending => return Poll::Pending,
            }
        }
    })
    .await
}

/// Connects and exchanges bytes after Arty relocates the connector.
async fn connect_relocated(
    (connector, address, Unaware(read_waiting_sender), Unaware(result_sender)): (
        MioConnector,
        SocketAddr,
        Unaware<mpsc::Sender<()>>,
        Unaware<mpsc::Sender<thread::ThreadId>>,
    ),
) -> thread::ThreadId {
    let mut stream = connector.execute(format!("http://{address}/").parse().unwrap()).await.unwrap();
    write_all(&mut stream, b"ping").await.unwrap();

    let mut read_waiting_sender = Some(read_waiting_sender);
    let mut response = [0; 4];
    let mut read = 0;
    poll_fn(|cx| {
        loop {
            let mut bytes = ReadBuf::new(&mut response[read..]);
            match Pin::new(&mut stream).poll_read(cx, bytes.unfilled()) {
                Poll::Pending => {
                    if let Some(sender) = read_waiting_sender.take() {
                        assert_eq!(read, 0, "partial pong must not be received before read readiness");
                        sender.send(()).unwrap();
                    }
                    return Poll::Pending;
                }
                Poll::Ready(Ok(())) => {
                    assert!(
                        read_waiting_sender.is_none(),
                        "peer sent pong before the destination read registered for readiness"
                    );
                    let length = bytes.filled().len();
                    assert!(length > 0, "a connected stream read must make progress");
                    read += length;
                    if read == response.len() {
                        return Poll::Ready(Ok(()));
                    }
                }
                Poll::Ready(Err(error)) => return Poll::Ready(Err(error)),
            }
        }
    })
    .await
    .unwrap();

    assert_eq!(&response, b"pong");

    let worker_id = thread::current().id();
    result_sender.send(worker_id).unwrap();
    worker_id
}

/// Executes an HTTP/1.1 request with the supplied TLS backend.
async fn request(context: &Context, uri: String, tls: TlsBackend) -> HttpResponse {
    let mut options = TransportOptions::default();
    options.request_filter = RequestFilter::HttpAndHttps;
    options.connect_timeout = LOOPBACK_TIMEOUT;
    options.supported_http_versions = vec![Version::HTTP_11];

    let handler = HyperTransportBuilder::new(
        connector(context, MioConnectorOptions::default()),
        Spawner::new_arty(context.scheduler().clone()),
        context.clock().clone(),
        HttpBodyBuilder::new_fake(),
        options,
        Sink::noop(),
    )
    .build(tls);
    let request = HttpRequestBuilder::new(&HttpBodyBuilder::new_fake()).get(uri).build().unwrap();
    handler
        .execute(request)
        .timeout(context.clock(), LOOPBACK_TIMEOUT)
        .await
        .unwrap()
        .unwrap()
}

/// Creates a connector on the test task's Arty worker.
fn connector(context: &Context, options: MioConnectorOptions) -> MioConnector {
    MioConnector::new(
        context.io().context::<MioContext>(|| Ok(MioOptions::default())).unwrap(),
        context.scheduler().clone(),
        context.clock().clone(),
        options,
    )
}

/// Starts the loopback TLS server used by both TLS backends.
///
/// The self-signed certificate identifies the loopback address, and the server
/// negotiates HTTP/1.1 through ALPN.
fn tls_server() -> (SocketAddr, rustls::pki_types::CertificateDer<'static>, JoinHandle<()>) {
    let listener = bind_loopback();
    let address = listener.local_addr().unwrap();
    let key = KeyPair::generate_for(&PKCS_RSA_SHA256).unwrap();
    let certificate = CertificateParams::new(vec![address.ip().to_string()])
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

    let server = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let connection = rustls::ServerConnection::new(Arc::new(configuration)).unwrap();
        let mut stream = rustls::StreamOwned::new(connection, stream);
        // The fixture accepts only a small loopback GET, so a fixed header bound prevents an
        // unexpectedly verbose request from growing this test helper without limit.
        let mut request = [0; 4_096];
        let mut request_length = 0;
        loop {
            let previous_length = request_length;
            let length = stream.read(&mut request[request_length..]).unwrap();
            assert_ne!(length, 0);
            request_length += length;
            if request[previous_length.saturating_sub(3)..request_length]
                .windows(4)
                .any(|window| window == b"\r\n\r\n")
            {
                break;
            }
            assert!(
                request_length < request.len(),
                "loopback TLS request headers filled the fixture buffer before the terminator"
            );
        }
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nOK")
            .unwrap();
        stream.flush().unwrap();
    });
    (address, certificate_der, server)
}

/// Connects a stream to an accepted loopback peer.
async fn connect_loopback(context: &Context, options: MioConnectorOptions) -> (MioStream, TcpStream) {
    let listener = bind_loopback();
    let address = listener.local_addr().unwrap();
    let stream = connector(context, options)
        .execute(format!("http://{address}/").parse().unwrap())
        .await
        .unwrap();
    let (peer, _) = listener.accept().unwrap();
    (stream, peer)
}

/// Searches an error source chain for an I/O kind.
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

/// Verifies the closed-registration stream error contract.
fn assert_closed_stream_error(error: &io::Error) {
    assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
}

/// Extracts direct stream poll results.
trait PollReadyExt<T> {
    /// Fails the test if the poll remains pending.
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

/// Records and forwards readiness wakes.
struct WakeForwarder {
    /// Notifies the test of each forwarded wake.
    sender: mpsc::Sender<()>,
    /// Carries the task waker.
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
