// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! HTTP server binary used as the target for HTTP load testing.

#![allow(
    missing_docs,
    reason = "This unpublished binary exposes command-line wiring only within the load-test harness"
)]

mod axum_app;
mod control;
mod dependency;
mod process_stats;
mod tls;
mod workload;

use performables::arc::Arc;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::sync::Arc as StdArc;
use std::time::UNIX_EPOCH;

use argh::FromArgs;
use axum::Router;
use axum::http::Version;
use fetch::tls::TlsOptions;
use fetch::tokio::TokioDeps;
use hyper::Request;
use hyper::body::Incoming;
use hyper_util::rt::{TokioExecutor, TokioIo};
use hyper_util::server;
use many_cpus::SystemHardware;
use observed::Sink;
use ohno::IntoAppError;
use rustls::DigitallySignedStruct;
use rustls::SignatureScheme;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use thread_aware::ThreadAware;
use tick::Clock;
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;
use tower::Service;
use tracing_appender::non_blocking::{NonBlockingBuilder, WorkerGuard};
use tracing_appender::rolling::{RollingFileAppender, Rotation};
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

use crate::control::ControlPlane;
use crate::dependency::{Dependency, DependencyMode};
use crate::tls::load_tls_config;
use crate::workload::RESPONSE_BODY_LENGTH;
use crate::workload::Workload;

#[cfg(not(miri))]
#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

const DEFAULT_PORT: u16 = 8080;
/// Largest accepted `--response-body-bytes`.
///
/// Response bodies are generated as slices of one static chunk, so this does not bound memory.
/// It is an arbitrary ceiling for local experiments, well above the scenario payloads.
const MAX_RESPONSE_BODY_BYTES: usize = 8 * 1024 * 1024;
const MAX_CONCURRENT_STREAMS: u32 = 8_000;

/// HTTP load testing server
///
/// The server can optionally be configured to use TLS with a self-signed certificate.
/// You can generate a self-signed certificate and private key using the provided
/// `generate-cert.ps1` script.
#[derive(FromArgs, Debug, Clone, ThreadAware)]
pub struct Args {
    /// port to listen on (default: 8080)
    #[argh(option, short = 'p', default = "DEFAULT_PORT")]
    port: u16,

    /// address to bind to (default: 0.0.0.0)
    #[argh(option, default = "IpAddr::V4(Ipv4Addr::UNSPECIFIED)")]
    // The bind address is immutable configuration and does not contain thread-local state.
    #[thread_aware(skip)]
    bind_address: IpAddr,

    /// processor budget for the hosting configuration (default: every processor)
    ///
    /// The server uses this value as the Tokio runtime processor budget.
    #[argh(option)]
    processors: Option<usize>,

    /// serving layer: `axum`
    #[argh(option, default = "ServingLayer::default()")]
    serving_layer: ServingLayer,

    /// path to TLS certificate in PEM format (cert.pem, self-signed dev cert ok)
    #[argh(option)]
    cert: Option<PathBuf>,

    /// path to unencrypted private key in PEM format (key.pem) matching --cert
    #[argh(option)]
    key: Option<PathBuf>,

    /// emit verbose diagnostics to a log file for troubleshooting purposes (very high overhead)
    #[argh(switch)]
    log_to_file: bool,

    /// simulated logical latency to inject into each request handler in milliseconds (default: no delay)
    #[argh(option)]
    logical_latency: Option<u64>,

    /// response bytes for request-response routes (default: 9216, maximum: 8388608)
    #[argh(option, default = "RESPONSE_BODY_LENGTH")]
    response_body_bytes: NonZeroUsize,

    /// base URL called by the `dependency` scenario
    ///
    /// Point this at a second server process, for example
    /// `http://127.0.0.1:8081/hello-world`, so its resource cost stays outside the measured process.
    #[argh(option)]
    dependency: Option<String>,

    /// downstream calls to make per request (default: 1). Only meaningful with --dependency.
    #[argh(option, default = "1")]
    dependency_calls: usize,

    /// whether downstream calls run one after another or all at once: `sequential` (default,
    /// latency adds up) or `parallel` (fan-out and fan-in, latency is the slowest call)
    #[argh(option, default = "DependencyMode::default()")]
    dependency_mode: DependencyMode,
}

impl Args {
    fn processor_count(&self) -> usize {
        self.processors
            .unwrap_or_else(|| SystemHardware::current().processors().len())
    }

    fn validate(&self) -> Result<(), ohno::AppError> {
        if self.processors == Some(0) {
            ohno::bail!("--processors must be greater than zero");
        }

        if self.dependency_calls == 0 {
            ohno::bail!("--dependency-calls must be greater than zero");
        }
        if self.response_body_bytes.get() > MAX_RESPONSE_BODY_BYTES {
            ohno::bail!("--response-body-bytes must be between 1 and 8388608");
        }

        Ok(())
    }
}

/// Which serving layer hosts the application.
///
/// All variants serve the identical [`Router`], so any measured difference is attributable to
/// the serving layer alone.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, ThreadAware)]
enum ServingLayer {
    /// `axum` and `hyper` on a work-stealing Tokio runtime.
    #[default]
    Axum,
}

impl ServingLayer {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Axum => "axum",
        }
    }
}

impl argh::FromArgValue for ServingLayer {
    fn from_arg_value(value: &str) -> Result<Self, String> {
        match value {
            "axum" => Ok(Self::Axum),
            other => Err(format!("unknown serving layer `{other}`, expected `axum`")),
        }
    }
}

/// Accepts self-signed certificates used by local dependency servers.
#[derive(Debug)]
struct NoCertificateVerification {
    supported_schemes: Vec<SignatureScheme>,
}

impl NoCertificateVerification {
    fn new(provider: &StdArc<CryptoProvider>) -> Self {
        Self {
            supported_schemes: provider
                .signature_verification_algorithms
                .supported_schemes(),
        }
    }
}

impl ServerCertVerifier for NoCertificateVerification {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.supported_schemes.clone()
    }
}

fn main() -> Result<(), ohno::AppError> {
    let args: Args = argh::from_env();
    args.validate()?;

    let _logging = args.log_to_file.then(initialize_logging).transpose()?;

    match args.serving_layer {
        ServingLayer::Axum => run_axum(args),
    }
}

/// Builds the one control plane the process measures through.
fn build_control_plane(args: &Args) -> Arc<ControlPlane> {
    Arc::new(ControlPlane::new(
        args.serving_layer.as_str(),
        args.processor_count(),
    ))
}

/// Finishes a downstream client, whichever runtime built it.
///
/// The downstream is another instance of this server, which serves HTTP/2 on cleartext with prior
/// knowledge and never negotiates, so the version is pinned rather than discovered. Cleartext has
/// to be allowed explicitly because the client refuses `http` by default; that is the right
/// default for a production caller and the wrong one for a loopback load test, where TLS would
/// only add a cost the comparison is not asking about.
fn build_dependency_client(builder: fetch::HttpClientBuilder) -> fetch::HttpClient {
    builder
        .supported_http_versions(&[Version::HTTP_2])
        .insecure_allow_http()
        .build()
}

/// Builds the downstream caller when the operator configured one.
///
/// The client is built by the caller on the serving runtime, so that a downstream call never
/// crosses a compatibility layer that the serving layer would then be charged for.
fn build_dependency(args: &Args, client: fetch::HttpClient) -> Option<Dependency> {
    let url = args.dependency.clone()?;

    println!(
        "Calling {url} {} time(s) per request, {}",
        args.dependency_calls, args.dependency_mode
    );

    Some(Dependency::new(
        client,
        url,
        args.dependency_calls,
        args.dependency_mode,
    ))
}

fn announce(args: &Args, addr: SocketAddr, tls_enabled: bool, protocols: &str) {
    println!("{args:#?}");
    println!(
        "Listening on {}://{}",
        if tls_enabled { "https" } else { "http" },
        addr
    );
    println!("HTTP protocols: {protocols}");
}

fn run_axum(args: Args) -> Result<(), ohno::AppError> {
    // Build the Tokio runtime manually because Tokio by default cannot make use of all
    // processors on a many-processor system with multiple NUMA nodes.
    let processor_count = args.processor_count();
    println!("Using {processor_count} processors for the Tokio runtime");

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .worker_threads(processor_count)
        .build()?;

    // Run the async main function on the runtime
    runtime.block_on(async_main(args))
}

async fn async_main(args: Args) -> Result<(), ohno::AppError> {
    // Load TLS config, if provided
    let tls_config = load_tls_config(&args)?;

    // Built on the Tokio runtime already serving this arm, so the downstream call runs natively.
    let dependency = args.dependency.is_some().then(|| {
        let clock = Clock::new_tokio();
        let tls = TlsOptions::builder_rustls()
            .crypto_provider(StdArc::new(rustls::crypto::aws_lc_rs::default_provider()))
            .server_certificate_verifier(|provider| {
                StdArc::new(NoCertificateVerification::new(&provider))
            })
            .build();
        build_dependency_client(
            fetch::HttpClient::builder_tokio(TokioDeps::with_clock(&clock, Sink::noop()))
                .tls_options(tls),
        )
    });
    let app = axum_app::build_app(Arc::new(Workload::new(
        args.clone(),
        dependency
            .and_then(|client| build_dependency(&args, client))
            .map(Arc::new),
        build_control_plane(&args),
    )));

    // Configure address to bind the server to
    let addr = SocketAddr::new(args.bind_address, args.port);

    // Configure and start the HTTP server
    let listener = tokio::net::TcpListener::bind(addr).await?;
    announce(&args, addr, tls_config.is_some(), "HTTP/1.1 and HTTP/2");

    // Start the server and serve the application using the hyper server
    serve_with_hyper(listener, app.clone(), tls_config).await?;

    Ok(())
}

async fn serve_with_hyper(
    listener: TcpListener,
    app: Router,
    tls_config: Option<rustls::ServerConfig>,
) -> Result<(), ohno::AppError> {
    let tls_config = tls_config.map(Arc::new);

    loop {
        let (socket, _remote_addr) = listener.accept().await?;
        let tower_service = app.clone();
        let tls_config = tls_config.clone();

        tokio::spawn(async move {
            // Handle TLS or plain TCP connection
            if let Some(tls_config) = tls_config {
                let tls_acceptor = TlsAcceptor::from(Arc::into_std_arc(tls_config));
                match tls_acceptor.accept(socket).await {
                    Ok(tls_stream) => {
                        handle_connection(
                            TokioIo::new(tls_stream),
                            tower_service,
                            MAX_CONCURRENT_STREAMS,
                        )
                        .await;
                    }
                    Err(e) => {
                        eprintln!("TLS handshake failed: {e}");
                    }
                }
            } else {
                handle_connection(TokioIo::new(socket), tower_service, MAX_CONCURRENT_STREAMS)
                    .await;
            }
        });
    }
}

/// Serve a single accepted connection, selecting the protocol handling per the run mode.
///
/// When `http1` is set the connection auto-detects HTTP/1.1 or HTTP/2 (negotiated via
/// TLS ALPN, or the HTTP/2 preface on cleartext) and handles HTTP/1.1 upgrades. Otherwise
/// the connection is served as HTTP/2 only, which covers h2c prior knowledge on cleartext.
async fn handle_connection<I>(io: I, app: Router, max_concurrent_streams: u32)
where
    I: hyper::rt::Read + hyper::rt::Write + Unpin + Send + 'static,
{
    let hyper_service =
        hyper::service::service_fn(move |request: Request<Incoming>| app.clone().call(request));

    // Configure the hyper server connection
    let mut builder = server::conn::auto::Builder::new(TokioExecutor::new());
    builder
        .http2()
        .max_concurrent_streams(max_concurrent_streams);

    let result = builder
        .serve_connection_with_upgrades(io, hyper_service)
        .await;

    if let Err(e) = result {
        eprintln!("failed to serve connection: {e}");
    }
}

fn initialize_logging() -> Result<WorkerGuard, ohno::AppError> {
    // The filename will be unique for each run, "http_load_server-unix_seconds.log".
    let unix_seconds = UNIX_EPOCH
        .elapsed()
        .into_app_err("Failed to read the system clock while creating the load server log")?
        .as_secs();
    let file_name = format!("http_load_server-{unix_seconds}.log");
    let log_path = PathBuf::from(".").join(&file_name);

    let file_appender = RollingFileAppender::builder()
        .rotation(Rotation::NEVER)
        .filename_prefix(&file_name)
        .build(".")
        .into_app_err(format!(
            "Failed to initialize load server log file: {}",
            log_path.display()
        ))?;

    let (non_blocking, guard) = NonBlockingBuilder::default()
        // NB! This is lossy - if the buffer is full, log lines are dropped.
        .buffered_lines_limit(100_000_000)
        .finish(file_appender);

    let file_layer = tracing_subscriber::fmt::layer()
        .with_writer(non_blocking)
        // No coloring codes or such fancy stuff in the file, please.
        .with_ansi(false);

    tracing_subscriber::registry()
        .with(file_layer)
        .try_init()
        .into_app_err("Failed to initialize load server file logging")?;

    Ok(guard)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serving_layer_cli_name_matches_the_type() {
        let args = Args::from_args(&["http_load_server"], &["--serving-layer", "axum"]).unwrap();

        assert_eq!(args.serving_layer, ServingLayer::Axum);
        assert_eq!(args.serving_layer.as_str(), "axum");
        _ = Args::from_args(&["http_load_server"], &["--serving-layer", "oxidizer"]).unwrap_err();
        _ = Args::from_args(&["http_load_server"], &["--serving-layer", "httpsys"]).unwrap_err();
        _ = Args::from_args(&["http_load_server"], &["--server-impl", "axum"]).unwrap_err();
    }

    #[test]
    fn response_size_preserves_default_and_rejects_out_of_range_values() {
        let args = Args::from_args(&["http_load_server"], &[]).unwrap();
        assert_eq!(args.response_body_bytes.get(), 9216);
        _ = Args::from_args(&["http_load_server"], &["--response-body-bytes", "0"]).unwrap_err();
        let args =
            Args::from_args(&["http_load_server"], &["--response-body-bytes", "8388609"]).unwrap();
        assert!(args.validate().is_err());
        let args =
            Args::from_args(&["http_load_server"], &["--response-body-bytes", "10240"]).unwrap();
        args.validate().unwrap();
        assert_eq!(args.response_body_bytes.get(), 10240);
    }

    #[test]
    fn bind_address_defaults_to_all_interfaces_and_accepts_loopback() {
        let args = Args::from_args(&["http_load_server"], &[]).unwrap();
        assert_eq!(args.bind_address, IpAddr::V4(Ipv4Addr::UNSPECIFIED));

        let args =
            Args::from_args(&["http_load_server"], &["--bind-address", "127.0.0.1"]).unwrap();
        assert_eq!(args.bind_address, IpAddr::V4(Ipv4Addr::LOCALHOST));
    }
}
