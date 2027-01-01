// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Proves the `rest_over_grpc::build` `tonic` bridge works end to end: a service
//! implemented only against tonic's generated `greeter_server::Greeter` trait is,
//! via the generated guarded adapter, also a `rest_over_grpc` service whose
//! `transcode` transcodes REST/JSON requests. It also verifies the generated
//! custom transcoder's query-pair limit.

use std::time::Duration;

use bytes::Bytes;
use futures::StreamExt as _;
use futures::executor::block_on;
use futures::stream::Empty;
use http_body_util::{BodyExt as _, Full};
use rest_over_grpc::serving::RestService;
use rest_over_grpc::transcoding::{HttpResponse, Transcode, TranscodeResponse};
use rest_over_grpc_tests::custom::{InMemoryLibrary, Transcoder as CustomTranscoder};
use rest_over_grpc_tests::tonic_bridge::greeter::__rest_over_grpc_bridge_Greeter::GreeterRestBridge;
use rest_over_grpc_tests::tonic_bridge::greeter::{HelloReply, HelloRequest, greeter_server};
use rest_over_grpc_tests::tonic_bridge::{GreeterService, Transcoder};
use tokio::task::JoinSet;
use tonic::{Request, Response, Status};
use tower_service::Service as _;

mod bridge_paths;

// Both the protobuf message and the generated adapter must remain addressable.
const _: Option<rest_over_grpc_tests::tonic_bridge::greeter::GreeterRestBridge> = None;

/// Provides a service with secret state for testing bridge redaction.
#[derive(Debug)]
struct SecretGreeterService {
    /// Distinguishes accidental service-state disclosure in bridge output.
    secret: &'static str,
}

#[tonic::async_trait]
impl greeter_server::Greeter for SecretGreeterService {
    type StreamGreetingsStream = Empty<Result<HelloReply, Status>>;

    async fn say_hello(&self, _request: Request<HelloRequest>) -> Result<Response<HelloReply>, Status> {
        Err(Status::internal(self.secret))
    }

    async fn stream_greetings(&self, _request: Request<HelloRequest>) -> Result<Response<Self::StreamGreetingsStream>, Status> {
        Err(Status::internal(self.secret))
    }
}

fn authenticated(name: &tonic::metadata::MetadataMap) -> Result<(), tonic::Status> {
    if name.get("authorization").is_some_and(|value| value == "Bearer trusted") {
        Ok(())
    } else {
        Err(tonic::Status::unauthenticated("REST authorization required"))
    }
}

fn authorized_headers() -> http::HeaderMap {
    let mut headers = http::HeaderMap::new();
    headers.insert(http::header::AUTHORIZATION, http::HeaderValue::from_static("Bearer trusted"));
    headers
}

/// Unwraps a unary [`TranscodeResponse`] into its buffered [`HttpResponse`].
fn unary(response: TranscodeResponse) -> HttpResponse {
    match response {
        TranscodeResponse::Unary(http) => Some(http),
        TranscodeResponse::Streaming(_) => None,
    }
    .expect("expected a unary response")
}

/// Collects a streaming [`TranscodeResponse`]'s frames, returning its content
/// type and concatenated body bytes.
fn streaming(response: TranscodeResponse) -> (String, Vec<u8>) {
    let stream = match response {
        TranscodeResponse::Streaming(stream) => Some(stream),
        TranscodeResponse::Unary(_) => None,
    }
    .expect("expected a streaming response");
    let content_type = stream.content_type().to_str().expect("generated content type is ASCII").to_owned();
    let body = block_on(async {
        let frames: Vec<Vec<u8>> = stream.into_frames().map(|frame| frame.expect("frame")).collect().await;
        frames.concat()
    });
    (content_type, body)
}

#[test]
fn tonic_bridge_transcodes_unary() {
    let response = unary(block_on(
        Transcoder::new(GreeterRestBridge::with_guard(GreeterService, authenticated)).transcode(
            "GET",
            "/v1/greet/World",
            authorized_headers(),
            b"",
        ),
    ));
    assert_eq!(response.status(), http::StatusCode::OK);
    let body: serde_json::Value = serde_json::from_slice(response.body()).expect("valid JSON body");
    assert_eq!(body["message"], "Hello, World!");
}

#[test]
fn dropping_unpolled_dispatch_futures_skips_body_and_handler() {
    use std::convert::Infallible;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::task::Poll;

    use bytes::Bytes;
    use http_body::Frame;
    use http_body_util::StreamBody;
    use rest_over_grpc::serving::serve_http;

    let invoked = AtomicBool::new(false);
    let service = Transcoder::new(GreeterRestBridge::with_guard(GreeterService, |_| {
        invoked.store(true, Ordering::Relaxed);
        Ok(())
    }));
    let path = "/v1/greet/World";
    let mut polled = false;
    let body = StreamBody::new(futures::stream::poll_fn(|_| {
        polled = true;
        Poll::Ready(None::<Result<Frame<Bytes>, Infallible>>)
    }));
    let request = http::Request::builder().uri(path).body(body).unwrap();
    drop(service.transcode("GET", path, http::HeaderMap::new(), b""));
    drop(serve_http(request, &service));
    assert!(!polled);
    assert!(!invoked.load(Ordering::Relaxed));
    assert_eq!(
        unary(block_on(service.transcode("GET", path, http::HeaderMap::new(), b""))).status(),
        http::StatusCode::OK
    );
    assert!(invoked.load(Ordering::Relaxed));
}

#[test]
fn tonic_bridge_debug_output_is_redacted() {
    let secret = "bridge-service-secret-sentinel";
    let bridge = GreeterRestBridge::with_guard(SecretGreeterService { secret }, authenticated);
    let debug_output = format!("{bridge:?}");
    assert!(!debug_output.is_empty());
    assert!(!debug_output.contains(secret));
}

#[test]
fn tonic_bridge_maps_handler_status_to_not_found() {
    let response = unary(block_on(
        Transcoder::new(GreeterRestBridge::with_guard(GreeterService, authenticated)).transcode(
            "GET",
            "/v1/greet/missing",
            authorized_headers(),
            b"",
        ),
    ));
    assert_eq!(response.status(), http::StatusCode::NOT_FOUND);
    let body: serde_json::Value = serde_json::from_slice(response.body()).expect("valid JSON body");
    assert_eq!(body["message"], "no greeting for that name");
}

#[test]
fn tonic_bridge_maps_status_to_not_found() {
    let response = unary(block_on(
        Transcoder::new(GreeterRestBridge::with_guard(GreeterService, authenticated)).transcode(
            "GET",
            "/v1/nope",
            authorized_headers(),
            b"",
        ),
    ));
    assert_eq!(response.status(), http::StatusCode::NOT_FOUND);
}

#[test]
fn tonic_bridge_transcodes_server_streaming_as_json_array() {
    let (content_type, body) = streaming(block_on(
        Transcoder::new(GreeterRestBridge::with_guard(GreeterService, authenticated)).transcode(
            "GET",
            "/v1/greet/World:stream",
            authorized_headers(),
            b"",
        ),
    ));
    assert_eq!(content_type, "application/json");
    let body: serde_json::Value = serde_json::from_slice(&body).expect("valid JSON array body");
    assert_eq!(body[0]["message"], "Hello, World!");
    assert_eq!(body[1]["message"], "Bye, World!");
}

#[test]
fn tonic_bridge_negotiates_ndjson_for_streaming() {
    let mut headers = authorized_headers();
    let _ = headers.insert(http::header::ACCEPT, http::HeaderValue::from_static("application/x-ndjson"));
    let (content_type, body) = streaming(block_on(
        Transcoder::new(GreeterRestBridge::with_guard(GreeterService, authenticated)).transcode(
            "GET",
            "/v1/greet/World:stream",
            headers,
            b"",
        ),
    ));
    assert_eq!(content_type, "application/x-ndjson");
    let text = String::from_utf8(body).expect("utf8 body");
    assert_eq!(text, "{\"message\":\"Hello, World!\"}\n{\"message\":\"Bye, World!\"}\n");
}

#[test]
fn tonic_bridge_considers_every_accept_header_line_by_quality() {
    let mut headers = authorized_headers();
    headers.append(http::header::ACCEPT, http::HeaderValue::from_static("application/json;q=0.2"));
    headers.append(http::header::ACCEPT, http::HeaderValue::from_static("text/event-stream;q=0.9"));
    let (content_type, body) = streaming(block_on(
        Transcoder::new(GreeterRestBridge::with_guard(GreeterService, authenticated)).transcode(
            "GET",
            "/v1/greet/World:stream",
            headers,
            b"",
        ),
    ));
    assert_eq!(content_type, "text/event-stream");
    assert!(String::from_utf8(body).unwrap().contains("data: {"));
}

#[test]
fn tonic_bridge_forwards_streaming_response_metadata() {
    use std::pin::Pin;

    use futures::stream::{self, Stream};
    use rest_over_grpc_tests::tonic_bridge::greeter::{HelloReply, HelloRequest, greeter_server};

    #[derive(Clone, Copy)]
    struct MetadataGreeter;

    #[tonic::async_trait]
    impl greeter_server::Greeter for MetadataGreeter {
        async fn say_hello(&self, _request: tonic::Request<HelloRequest>) -> Result<tonic::Response<HelloReply>, tonic::Status> {
            Err(tonic::Status::unimplemented("unary is not exercised by this test"))
        }

        type StreamGreetingsStream = Pin<Box<dyn Stream<Item = Result<HelloReply, tonic::Status>> + Send + 'static>>;

        async fn stream_greetings(
            &self,
            _request: tonic::Request<HelloRequest>,
        ) -> Result<tonic::Response<Self::StreamGreetingsStream>, tonic::Status> {
            let items = stream::iter(vec![Ok(HelloReply { message: "hi".to_owned() })]);
            let mut response = tonic::Response::new(Box::pin(items) as Self::StreamGreetingsStream);
            let _ = response
                .metadata_mut()
                .insert("x-greeting-source", tonic::metadata::MetadataValue::from_static("stream"));
            Ok(response)
        }
    }

    let response = block_on(
        Transcoder::new(GreeterRestBridge::with_guard(MetadataGreeter, authenticated)).transcode(
            "GET",
            "/v1/greet/World:stream",
            authorized_headers(),
            b"",
        ),
    );
    let stream = match response {
        TranscodeResponse::Streaming(stream) => stream,
        TranscodeResponse::Unary(_) => panic!("expected a streaming response"),
    };
    assert_eq!(
        stream
            .headers()
            .get("x-greeting-source")
            .expect("initial response metadata is forwarded"),
        "stream"
    );
}

#[test]
fn tonic_bridge_rejects_unauthenticated_unary_and_stream_before_invocation() {
    use std::pin::Pin;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use futures::stream::Stream;
    use rest_over_grpc_tests::tonic_bridge::greeter::{HelloReply, HelloRequest, greeter_server};

    struct Counted(Arc<AtomicUsize>);
    #[tonic::async_trait]
    impl greeter_server::Greeter for Counted {
        async fn say_hello(&self, request: tonic::Request<HelloRequest>) -> Result<tonic::Response<HelloReply>, tonic::Status> {
            assert_eq!(request.metadata().get("authorization").unwrap(), "Bearer trusted");
            self.0.fetch_add(1, Ordering::Relaxed);
            Ok(tonic::Response::new(HelloReply::default()))
        }
        type StreamGreetingsStream = Pin<Box<dyn Stream<Item = Result<HelloReply, tonic::Status>> + Send + 'static>>;
        async fn stream_greetings(
            &self,
            request: tonic::Request<HelloRequest>,
        ) -> Result<tonic::Response<Self::StreamGreetingsStream>, tonic::Status> {
            assert_eq!(request.metadata().get("authorization").unwrap(), "Bearer trusted");
            self.0.fetch_add(1, Ordering::Relaxed);
            Ok(tonic::Response::new(Box::pin(futures::stream::empty())))
        }
    }
    let calls = Arc::new(AtomicUsize::new(0));
    let bridge = GreeterRestBridge::with_guard(Counted(Arc::clone(&calls)), authenticated);
    let transcoder = Transcoder::new(bridge);
    for path in ["/v1/greet/World", "/v1/greet/World:stream"] {
        let response = unary(block_on(transcoder.transcode("GET", path, http::HeaderMap::new(), b"")));
        assert_eq!(response.status(), http::StatusCode::UNAUTHORIZED);
    }
    assert_eq!(calls.load(Ordering::Relaxed), 0);
    let response = unary(block_on(transcoder.transcode("GET", "/v1/greet/World", authorized_headers(), b"")));
    assert_eq!(response.status(), http::StatusCode::OK);
    let _ = streaming(block_on(transcoder.transcode(
        "GET",
        "/v1/greet/World:stream",
        authorized_headers(),
        b"",
    )));
    assert_eq!(calls.load(Ordering::Relaxed), 2);
}

const PHASE_LIMIT: Duration = Duration::from_secs(10);

#[expect(clippy::panic, reason = "the test must identify which loopback phase timed out")]
async fn within<T>(limit: Duration, phase: &str, operation: impl Future<Output = T>) -> T {
    tokio::time::timeout(limit, operation)
        .await
        .unwrap_or_else(|_| panic!("loopback bridge timed out during {phase}"))
}

async fn expect_stream_end(stream: &mut (impl futures::Stream + Unpin), limit: Duration) {
    assert!(within(limit, "gRPC stream EOF", stream.next()).await.is_none());
}

#[expect(clippy::unwrap_used, reason = "the fixture must have exactly one server that exited successfully")]
async fn join_server(mut server: JoinSet<Result<(), tonic::transport::Error>>, limit: Duration) {
    within(limit, "server shutdown", server.join_next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

// Duplex streams need timers but not Tokio's OS I/O driver, which Windows Miri cannot start.
fn bridge_runtime() -> tokio::runtime::Builder {
    let mut builder = tokio::runtime::Builder::new_current_thread();
    builder.enable_time();
    builder
}

#[test]
#[should_panic(expected = "loopback bridge timed out during gRPC stream EOF")]
fn pending_stream_identifies_stalled_eof() {
    bridge_runtime()
        .start_paused(true)
        .build()
        .unwrap()
        .block_on(expect_stream_end(&mut futures::stream::pending::<()>(), PHASE_LIMIT));
}

#[test]
#[should_panic(expected = "loopback bridge timed out during server shutdown")]
fn pending_server_identifies_stalled_shutdown() {
    bridge_runtime().start_paused(true).build().unwrap().block_on(async {
        let mut server = JoinSet::new();
        server.spawn(std::future::pending());
        join_server(server, PHASE_LIMIT).await;
    });
}

#[test]
fn protected_bridge_matches_tonic_transport_identity_and_permission_checks() {
    bridge_runtime().build().unwrap().block_on(check_authorization_parity());
}

#[expect(
    clippy::too_many_lines,
    clippy::unwrap_used,
    clippy::panic,
    reason = "one end-to-end authorization parity scenario across both transports"
)]
async fn check_authorization_parity() {
    use std::pin::Pin;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use futures::stream::{self, Stream};
    use hyper_util::rt::TokioIo;

    const READER: &str = "Bearer reader-1";
    const GUEST: &str = "Bearer guest-1";

    fn greeting_policy(metadata: &tonic::metadata::MetadataMap) -> Result<(), tonic::Status> {
        match metadata.get("authorization").and_then(|value| value.to_str().ok()) {
            Some(READER) => Ok(()),
            Some(GUEST) => Err(tonic::Status::permission_denied("greeting read permission required")),
            _ => Err(tonic::Status::unauthenticated("recognized identity required")),
        }
    }

    #[derive(Clone)]
    struct ProtectedGreeter(Arc<AtomicUsize>);

    #[tonic::async_trait]
    impl greeter_server::Greeter for ProtectedGreeter {
        async fn say_hello(&self, request: tonic::Request<HelloRequest>) -> Result<tonic::Response<HelloReply>, tonic::Status> {
            assert_eq!(request.metadata().get("authorization").unwrap(), READER);
            self.0.fetch_add(1, Ordering::Relaxed);
            Ok(tonic::Response::new(HelloReply {
                message: format!("Hello, {}!", request.into_inner().name),
            }))
        }

        type StreamGreetingsStream = Pin<Box<dyn Stream<Item = Result<HelloReply, tonic::Status>> + Send + 'static>>;

        async fn stream_greetings(
            &self,
            request: tonic::Request<HelloRequest>,
        ) -> Result<tonic::Response<Self::StreamGreetingsStream>, tonic::Status> {
            assert_eq!(request.metadata().get("authorization").unwrap(), READER);
            self.0.fetch_add(1, Ordering::Relaxed);
            let reply = HelloReply {
                message: format!("Hello, {}!", request.into_inner().name),
            };
            Ok(tonic::Response::new(Box::pin(stream::iter([Ok(reply)]))))
        }
    }

    let calls = Arc::new(AtomicUsize::new(0));
    let service = ProtectedGreeter(Arc::clone(&calls));
    let transcoder = Transcoder::new(GreeterRestBridge::with_guard(service.clone(), greeting_policy));
    let (client, connection) = tokio::io::duplex(64 * 1024);
    let incoming = stream::iter([Ok::<_, std::io::Error>(connection)]).chain(stream::pending());
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();
    // Dropping the set aborts the server if any phase times out or an assertion fails.
    let mut server = JoinSet::new();
    server.spawn(async move {
        tonic::transport::Server::builder()
            // Otherwise Hyper reads the host clock to generate the Date header.
            .layer(tower::util::MapResponseLayer::new(|mut response: http::Response<_>| {
                response
                    .headers_mut()
                    .insert(http::header::DATE, http::HeaderValue::from_static("Thu, 01 Jan 1970 00:00:00 GMT"));
                response
            }))
            .add_service(greeter_server::GreeterServer::with_interceptor(
                service,
                |request: tonic::Request<()>| {
                    greeting_policy(request.metadata())?;
                    Ok(request)
                },
            ))
            .serve_with_incoming_shutdown(incoming, async {
                let _ = shutdown_rx.await;
            })
            .await
    });
    let endpoint = tonic::transport::Endpoint::from_static("http://greeter.test");
    let mut client = Some(client);
    let connector = tower::service_fn(move |_| {
        std::future::ready(
            client
                .take()
                .map(TokioIo::new)
                .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::NotConnected)),
        )
    });
    let channel = within(PHASE_LIMIT, "gRPC connect", endpoint.connect_with_connector(connector))
        .await
        .unwrap();
    let mut grpc = tonic::client::Grpc::new(channel);

    for (credential, rest_status, grpc_code) in [
        (None, http::StatusCode::UNAUTHORIZED, tonic::Code::Unauthenticated),
        (Some(GUEST), http::StatusCode::FORBIDDEN, tonic::Code::PermissionDenied),
    ] {
        let mut headers = http::HeaderMap::new();
        if let Some(credential) = credential {
            headers.insert(http::header::AUTHORIZATION, http::HeaderValue::from_static(credential));
        }
        for (path, rpc) in [
            ("/v1/greet/World", "/greeter.Greeter/SayHello"),
            ("/v1/greet/World:stream", "/greeter.Greeter/StreamGreetings"),
        ] {
            let response = unary(
                within(
                    PHASE_LIMIT,
                    "REST rejection",
                    transcoder.transcode("GET", path, headers.clone(), b""),
                )
                .await,
            );
            assert_eq!(response.status(), rest_status);
            let mut request = tonic::Request::new(HelloRequest { name: "World".to_owned() });
            if let Some(credential) = credential {
                request.metadata_mut().insert("authorization", credential.parse().unwrap());
            }
            let rpc = http::uri::PathAndQuery::from_static(rpc);
            let error = within(PHASE_LIMIT, "gRPC rejection", async {
                grpc.ready().await.unwrap();
                if path.ends_with(":stream") {
                    grpc.server_streaming::<HelloRequest, HelloReply, _>(request, rpc, tonic_prost::ProstCodec::default())
                        .await
                        .err()
                        .unwrap()
                } else {
                    grpc.unary::<HelloRequest, HelloReply, _>(request, rpc, tonic_prost::ProstCodec::default())
                        .await
                        .err()
                        .unwrap()
                }
            })
            .await;
            assert_eq!(error.code(), grpc_code);
        }
    }
    assert_eq!(calls.load(Ordering::Relaxed), 0);

    let mut headers = http::HeaderMap::new();
    headers.insert(http::header::AUTHORIZATION, http::HeaderValue::from_static(READER));
    let response = unary(
        within(
            PHASE_LIMIT,
            "REST unary",
            transcoder.transcode("GET", "/v1/greet/World", headers.clone(), b""),
        )
        .await,
    );
    assert_eq!(response.status(), http::StatusCode::OK);
    let body: serde_json::Value = serde_json::from_slice(response.body()).unwrap();
    assert_eq!(body["message"], "Hello, World!");
    let response = within(
        PHASE_LIMIT,
        "REST stream start",
        transcoder.transcode("GET", "/v1/greet/World:stream", headers, b""),
    )
    .await;
    let TranscodeResponse::Streaming(stream) = response else {
        panic!("expected authorized REST stream");
    };
    let frames: Vec<_> = within(PHASE_LIMIT, "REST stream EOF", stream.into_frames().collect()).await;
    assert!(frames.iter().all(Result::is_ok));
    let body = frames.into_iter().map(Result::unwrap).collect::<Vec<_>>().concat();
    let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body[0]["message"], "Hello, World!");
    assert_eq!(calls.load(Ordering::Relaxed), 2);

    let mut unary_request = tonic::Request::new(HelloRequest { name: "World".to_owned() });
    unary_request.metadata_mut().insert("authorization", READER.parse().unwrap());
    let response: tonic::Response<HelloReply> = within(PHASE_LIMIT, "gRPC unary", async {
        grpc.ready().await.unwrap();
        grpc.unary(
            unary_request,
            http::uri::PathAndQuery::from_static("/greeter.Greeter/SayHello"),
            tonic_prost::ProstCodec::default(),
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(response.into_inner().message, "Hello, World!");
    let mut stream_request = tonic::Request::new(HelloRequest { name: "World".to_owned() });
    stream_request.metadata_mut().insert("authorization", READER.parse().unwrap());
    let response: tonic::Response<tonic::Streaming<HelloReply>> = within(PHASE_LIMIT, "gRPC stream start", async {
        grpc.ready().await.unwrap();
        grpc.server_streaming(
            stream_request,
            http::uri::PathAndQuery::from_static("/greeter.Greeter/StreamGreetings"),
            tonic_prost::ProstCodec::default(),
        )
        .await
    })
    .await
    .unwrap();
    let mut stream = response.into_inner();
    let first = within(PHASE_LIMIT, "gRPC first message", stream.message()).await.unwrap().unwrap();
    assert_eq!(first.message, "Hello, World!");
    expect_stream_end(&mut stream, PHASE_LIMIT).await;
    assert_eq!(calls.load(Ordering::Relaxed), 4);
    drop(stream);
    drop(grpc);
    shutdown_tx.send(()).unwrap();
    join_server(server, PHASE_LIMIT).await;
}

#[test]
fn tonic_bridge_explicitly_acknowledges_external_authentication() {
    let response = unary(block_on(
        Transcoder::new(GreeterRestBridge::externally_authenticated(GreeterService)).transcode(
            "GET",
            "/v1/greet/World",
            http::HeaderMap::new(),
            b"",
        ),
    ));
    assert_eq!(response.status(), http::StatusCode::OK);
}

#[test]
fn generated_transcoder_enforces_query_pair_limit() {
    // The documented query budget admits 128 pairs. Repeated `tags` values keep
    // every pair valid so only the pair count determines the 128/129 boundary.
    let target = format!("/v1/shelves:search?{}", vec!["tags=value"; 128].join("&"));
    let response = unary(block_on(CustomTranscoder::new(InMemoryLibrary).transcode(
        "GET",
        &target,
        http::HeaderMap::new(),
        b"",
    )));
    assert_eq!(response.status(), http::StatusCode::OK);
    let body: serde_json::Value = serde_json::from_slice(response.body()).unwrap();
    assert_eq!(body["tags"].as_array().unwrap().len(), 128);

    let target = format!("/v1/shelves:search?{}", vec!["tags=value"; 129].join("&"));
    let response = unary(block_on(CustomTranscoder::new(InMemoryLibrary).transcode(
        "GET",
        &target,
        http::HeaderMap::new(),
        b"",
    )));
    assert_eq!(response.status(), http::StatusCode::BAD_REQUEST);
    let body: serde_json::Value = serde_json::from_slice(response.body()).unwrap();
    assert_eq!(body["code"], 3);
    assert!(!body["message"].as_str().unwrap().is_empty());
}

#[test]
fn tonic_bridge_preserves_error_details_and_metadata_at_each_stage() {
    use std::pin::Pin;

    use futures::stream::{self, Stream};
    use http::{HeaderMap, HeaderValue};
    use rest_over_grpc_tests::tonic_bridge::greeter::{HelloReply, HelloRequest, greeter_server};

    fn failure() -> tonic::Status {
        let mut status = tonic::Status::with_details(tonic::Code::InvalidArgument, "bad greeting", bytes::Bytes::from_static(b"\x00\xff"));
        let mut headers = HeaderMap::new();
        headers.insert("x-reason", HeaderValue::from_static("invalid"));
        headers.insert("x-opaque", HeaderValue::from_bytes(b"\x80").unwrap());
        headers.insert("trace-bin", HeaderValue::from_static("Af4"));
        headers.insert("broken-bin", HeaderValue::from_static("{}.."));
        *status.metadata_mut() = tonic::metadata::MetadataMap::from_headers(headers);
        status
    }

    struct Failing;
    #[tonic::async_trait]
    impl greeter_server::Greeter for Failing {
        async fn say_hello(&self, _: tonic::Request<HelloRequest>) -> Result<tonic::Response<HelloReply>, tonic::Status> {
            Err(failure())
        }
        type StreamGreetingsStream = Pin<Box<dyn Stream<Item = Result<HelloReply, tonic::Status>> + Send + 'static>>;
        async fn stream_greetings(
            &self,
            request: tonic::Request<HelloRequest>,
        ) -> Result<tonic::Response<Self::StreamGreetingsStream>, tonic::Status> {
            if request.into_inner().name == "init" {
                return Err(failure());
            }
            Ok(tonic::Response::new(Box::pin(stream::iter(vec![Err(failure())]))))
        }
    }

    let transcoder = Transcoder::new(GreeterRestBridge::with_guard(Failing, authenticated));
    for path in ["/v1/greet/World", "/v1/greet/init:stream"] {
        let response = unary(block_on(transcoder.transcode("GET", path, authorized_headers(), b"")));
        assert_eq!(response.status(), http::StatusCode::BAD_REQUEST);
        assert_eq!(response.headers().get("x-reason").unwrap(), "invalid");
        let body: serde_json::Value = serde_json::from_slice(response.body()).unwrap();
        assert_eq!(
            body["details"][0],
            serde_json::json!({
                "kind": "grpc-status-details-bin",
                "encoding": "base64",
                "value": "AP8="
            })
        );
        assert_eq!(body["details"].as_array().unwrap().len(), 1);
    }
    let response = block_on(transcoder.transcode("GET", "/v1/greet/World:stream", authorized_headers(), b""));
    let TranscodeResponse::Streaming(stream) = response else {
        panic!("expected stream");
    };
    assert!(
        stream.headers().get("x-reason").is_none(),
        "item metadata cannot alter committed headers"
    );
    let frames: Vec<_> = block_on(stream.into_frames().collect());
    let error = frames[0].as_ref().unwrap_err();
    assert_eq!(error.code(), rest_over_grpc::handling::Code::InvalidArgument);
    assert_eq!(
        error.details()[0],
        serde_json::json!({
            "kind": "grpc-status-details-bin",
            "encoding": "base64",
            "value": "AP8="
        })
    );
    assert!(error.details().contains(&serde_json::json!({
        "kind": "grpc-metadata",
        "name": "x-reason",
        "value": "invalid"
    })));
    assert!(error.details().contains(&serde_json::json!({
        "kind": "grpc-metadata",
        "name": "trace-bin",
        "encoding": "base64",
        "value": "Af4="
    })));
    assert!(error.details().contains(&serde_json::json!({
        "kind": "grpc-metadata",
        "name": "x-opaque",
        "encoding": "base64",
        "representation": "encoded-header",
        "value": "gA=="
    })));
    assert!(error.details().contains(&serde_json::json!({
        "kind": "grpc-metadata",
        "name": "broken-bin",
        "encoding": "base64",
        "representation": "encoded-header",
        "value": "e30uLg=="
    })));
}

#[test]
fn tonic_bridge_forwards_http_extensions_through_serve_http_and_rest_service() {
    use std::pin::Pin;
    use std::sync::Arc;

    use futures::stream::{self, Stream};
    use rest_over_grpc::serving::serve_http;
    use rest_over_grpc_tests::tonic_bridge::greeter::{HelloReply, HelloRequest, greeter_server};

    #[derive(Clone, Debug, PartialEq, Eq)]
    struct ValidatedIdentity {
        subject: String,
    }

    #[derive(Clone, Copy)]
    struct IdentityGreeter;

    #[tonic::async_trait]
    impl greeter_server::Greeter for IdentityGreeter {
        async fn say_hello(&self, request: tonic::Request<HelloRequest>) -> Result<tonic::Response<HelloReply>, tonic::Status> {
            let subject = request
                .extensions()
                .get::<ValidatedIdentity>()
                .map(|id| id.subject.clone())
                .ok_or_else(|| tonic::Status::unauthenticated("missing ValidatedIdentity extension"))?;
            Ok(tonic::Response::new(HelloReply {
                message: format!("Hello, {} (as {subject})!", request.into_inner().name),
            }))
        }

        type StreamGreetingsStream = Pin<Box<dyn Stream<Item = Result<HelloReply, tonic::Status>> + Send + 'static>>;

        async fn stream_greetings(
            &self,
            request: tonic::Request<HelloRequest>,
        ) -> Result<tonic::Response<Self::StreamGreetingsStream>, tonic::Status> {
            let subject = request
                .extensions()
                .get::<ValidatedIdentity>()
                .map(|id| id.subject.clone())
                .ok_or_else(|| tonic::Status::unauthenticated("missing ValidatedIdentity extension"))?;
            let reply = HelloReply {
                message: format!("Stream, {} (as {subject})!", request.into_inner().name),
            };
            Ok(tonic::Response::new(Box::pin(stream::iter([Ok(reply)]))))
        }
    }

    let make_request = |uri: &str, subject: Option<&str>| {
        let mut req = http::Request::builder()
            .method(http::Method::GET)
            .uri(uri)
            .body(Full::new(Bytes::new()))
            .unwrap();
        if let Some(subject) = subject {
            req.extensions_mut().insert(ValidatedIdentity {
                subject: subject.to_owned(),
            });
        }
        req
    };

    let transcoder = Arc::new(Transcoder::new(GreeterRestBridge::externally_authenticated(IdentityGreeter)));

    // 1. serve_http forwards extensions to both unary and server-streaming tonic handlers.
    let unary_resp = block_on(serve_http(make_request("/v1/greet/World", Some("alice@contoso")), &transcoder));
    assert_eq!(unary_resp.status(), http::StatusCode::OK);
    let unary_bytes = block_on(unary_resp.into_body().collect()).unwrap().to_bytes();
    let unary_json: serde_json::Value = serde_json::from_slice(&unary_bytes).unwrap();
    assert_eq!(unary_json["message"], "Hello, World (as alice@contoso)!");

    let stream_resp = block_on(serve_http(
        make_request("/v1/greet/World:stream", Some("alice@contoso")),
        &transcoder,
    ));
    assert_eq!(stream_resp.status(), http::StatusCode::OK);
    let stream_bytes = block_on(stream_resp.into_body().collect()).unwrap().to_bytes();
    let stream_json: serde_json::Value = serde_json::from_slice(&stream_bytes).unwrap();
    assert_eq!(stream_json[0]["message"], "Stream, World (as alice@contoso)!");

    // 2. RestService (tower::Service) over Arc<Transcoder> forwards extensions too.
    let mut service = RestService::new(Arc::clone(&transcoder));
    let tower_unary = block_on(service.call(make_request("/v1/greet/Tower", Some("bob@contoso")))).unwrap();
    assert_eq!(tower_unary.status(), http::StatusCode::OK);
    let tower_unary_bytes = block_on(tower_unary.into_body().collect()).unwrap().to_bytes();
    let tower_unary_json: serde_json::Value = serde_json::from_slice(&tower_unary_bytes).unwrap();
    assert_eq!(tower_unary_json["message"], "Hello, Tower (as bob@contoso)!");

    let tower_stream = block_on(service.call(make_request("/v1/greet/Tower:stream", Some("bob@contoso")))).unwrap();
    assert_eq!(tower_stream.status(), http::StatusCode::OK);
    let tower_stream_bytes = block_on(tower_stream.into_body().collect()).unwrap().to_bytes();
    let tower_stream_json: serde_json::Value = serde_json::from_slice(&tower_stream_bytes).unwrap();
    assert_eq!(tower_stream_json[0]["message"], "Stream, Tower (as bob@contoso)!");

    // 3. Direct transcode_with_extensions forwards extensions.
    let mut direct_ext = http::Extensions::new();
    direct_ext.insert(ValidatedIdentity {
        subject: "carol@contoso".to_owned(),
    });
    let direct_resp = unary(block_on(transcoder.transcode_with_extensions(
        "GET",
        "/v1/greet/Direct",
        http::HeaderMap::new(),
        direct_ext,
        b"",
    )));
    assert_eq!(direct_resp.status(), http::StatusCode::OK);
    let direct_json: serde_json::Value = serde_json::from_slice(direct_resp.body()).unwrap();
    assert_eq!(direct_json["message"], "Hello, Direct (as carol@contoso)!");

    // 4. Absent extension is observed as None by the tonic handler.
    let missing_resp = block_on(service.call(make_request("/v1/greet/NoExt", None))).unwrap();
    assert_eq!(missing_resp.status(), http::StatusCode::UNAUTHORIZED);
}

#[test]
fn from_tonic_builder_supports_externally_authenticated_and_transcode_builder_trait() {
    use rest_over_grpc::transcoding::TranscodeBuilder;

    fn mount_externally_authenticated<B: TranscodeBuilder>(builder: B) -> RestService<B::Output> {
        RestService::new(builder.externally_authenticated())
    }

    let request = || {
        http::Request::builder()
            .method(http::Method::GET)
            .uri("/v1/greet/Builder")
            .body(Full::new(Bytes::new()))
            .unwrap()
    };

    // 1. Generic TranscodeBuilder consumer (zero turbofish, no bridge name) that
    // assumes an upstream layer enforces authentication and authorization; this
    // test deliberately omits that upstream layer.
    let mut wrapped = mount_externally_authenticated(Transcoder::from_tonic(GreeterService));
    let wrapped_resp = block_on(wrapped.call(request())).unwrap();
    assert_eq!(wrapped_resp.status(), http::StatusCode::OK);
    let wrapped_bytes = block_on(wrapped_resp.into_body().collect()).unwrap().to_bytes();
    let wrapped_json: serde_json::Value = serde_json::from_slice(&wrapped_bytes).unwrap();
    assert_eq!(wrapped_json["message"], "Hello, Builder!");

    // 2. Direct inherent externally_authenticated() on the builder.
    let mut direct = RestService::new(Transcoder::from_tonic(GreeterService).externally_authenticated());
    let direct_resp = block_on(direct.call(request())).unwrap();
    assert_eq!(direct_resp.status(), http::StatusCode::OK);
}

#[test]
fn from_tonic_builder_with_guard_enforces_metadata_authorization() {
    let request = |authorized: bool| {
        let mut builder = http::Request::builder().method(http::Method::GET).uri("/v1/greet/Builder");
        if authorized {
            builder = builder.header(http::header::AUTHORIZATION, "Bearer trusted");
        }
        builder.body(Full::new(Bytes::new())).unwrap()
    };

    let mut guarded = RestService::new(Transcoder::from_tonic(GreeterService).with_guard(authenticated));
    let unauth_resp = block_on(guarded.call(request(false))).unwrap();
    assert_eq!(unauth_resp.status(), http::StatusCode::UNAUTHORIZED);
    let auth_resp = block_on(guarded.call(request(true))).unwrap();
    assert_eq!(auth_resp.status(), http::StatusCode::OK);
    let auth_bytes = block_on(auth_resp.into_body().collect()).unwrap().to_bytes();
    let auth_json: serde_json::Value = serde_json::from_slice(&auth_bytes).unwrap();
    assert_eq!(auth_json["message"], "Hello, Builder!");
}
