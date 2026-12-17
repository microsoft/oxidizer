// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! [`ClientConnector`]: layered service producing a [`TrackedStream`] for
//! every successful connect, applying connect-timeout and HTTP-version
//! verification along the way.

use std::marker::PhantomData;
use std::time::Duration;

use fetch_options::{ConnectionInfo, ConnectionLifetime, PoolIndex};
use http::Version;
use http_extensions::{HttpError, Result};
use hyper_util::client::legacy::connect::{Connected, Connection};
use observed::context::Transfer;
use observed::{Sink, Text, emit};
use seatbelt::RecoveryInfo;
use templated_uri::BaseUri;
use tick::{Clock, FutureExt, Stopwatch};

use crate::connection::connect::Connect;
use crate::connection::io::HyperIo;
use crate::connection::tracked_stream::TrackedStream;
use crate::error_labels::{LABEL_CONNECT, LABEL_HTTP_VERSION_UNSUPPORTED, collect_error_labels};
use crate::telemetry::{ClientAttributes, ConnectionAbandoned, ConnectionError, ConnectionStart, ConnectionSuccess, protocol_version};

/// A connector service that applies connect-timeout, version verification,
/// and lifecycle tracking on top of a user-supplied [`Connect`].
pub(crate) struct ClientConnector<C, S> {
    connector: C,
    clock: Clock,
    connect_timeout: Duration,
    supported_versions: Vec<Version>,
    sink: Sink,
    client_attributes: Option<ClientAttributes>,
    pool_index: PoolIndex,
    connection_lifetime: ConnectionLifetime,
    _marker: PhantomData<fn() -> S>,
}

impl<C: Clone, S> Clone for ClientConnector<C, S> {
    fn clone(&self) -> Self {
        Self {
            connector: self.connector.clone(),
            clock: self.clock.clone(),
            connect_timeout: self.connect_timeout,
            supported_versions: self.supported_versions.clone(),
            sink: self.sink.clone(),
            client_attributes: self.client_attributes.clone(),
            pool_index: self.pool_index,
            connection_lifetime: self.connection_lifetime.clone(),
            _marker: PhantomData,
        }
    }
}

impl<C, S> ClientConnector<C, S> {
    #[expect(
        clippy::too_many_arguments,
        reason = "each argument has its own type, so the compiler rejects a call that mixes two of them up"
    )]
    pub(crate) fn new(
        connector: C,
        clock: Clock,
        connect_timeout: Duration,
        supported_versions: Vec<Version>,
        sink: Sink,
        client_attributes: Option<ClientAttributes>,
        pool_index: PoolIndex,
        connection_lifetime: ConnectionLifetime,
    ) -> Self {
        Self {
            connector,
            clock,
            connect_timeout,
            supported_versions,
            sink,
            client_attributes,
            pool_index,
            connection_lifetime,
            _marker: PhantomData,
        }
    }
}

impl<C, S> layered::Service<BaseUri> for ClientConnector<C, S>
where
    C: Connect<S>,
    S: HyperIo,
{
    type Out = Result<TrackedStream<S>>;

    async fn execute(&self, input: BaseUri) -> Self::Out {
        let max_age = self.connection_lifetime.resolve();

        let connection = connect_with_timeout(
            self.connector.execute(input.clone()),
            input.clone(),
            &self.clock,
            self.connect_timeout,
            &self.sink,
            self.client_attributes.as_ref(),
        )
        .await?;

        let connected = connection.connected();
        verify_protocol_version(&connected, &input, &self.supported_versions)?;

        Ok(TrackedStream::new(
            connection,
            input,
            ConnectionInfo::new(connection_now(&self.clock), self.pool_index, max_age),
            self.sink.clone(),
            self.client_attributes.clone(),
            connected,
        ))
    }
}

/// Builds a `Fn() -> Instant` closure backed by `clock`, for handing to
/// [`ConnectionInfo::new`]. Cloning the [`Clock`] is cheap and lets the
/// closure outlive the borrow.
fn connection_now(clock: &Clock) -> impl Fn() -> std::time::Instant + Send + Sync + 'static {
    let clock = clock.clone();
    move || clock.instant()
}

async fn connect_with_timeout<S>(
    future: impl Future<Output = Result<S>>,
    base_uri: BaseUri,
    clock: &Clock,
    connect_timeout: Duration,
    sink: &Sink,
    client_attributes: Option<&ClientAttributes>,
) -> Result<S>
where
    S: Connection,
{
    emit!(
        sink,
        ConnectionStart {
            server_address: base_uri.host(),
            server_port: base_uri.effective_port(),
            scheme: base_uri.scheme().as_str(),
            url_full: &base_uri,
            runtime: client_attributes.map(|attributes| attributes.runtime.clone()),
            transport: client_attributes.map(|attributes| attributes.transport.clone()),
            io: client_attributes.map(|attributes| attributes.io.clone()),
            client_name: client_attributes.map(|attributes| attributes.client_name.clone()),
        }
    );

    let mut guard = ConnectionSetupGuard::new(&base_uri, clock, sink, client_attributes);
    let result = future.timeout(clock, connect_timeout).await;
    let setup_duration_secs = guard.finish();

    let error = match result {
        Ok(Ok(connection)) => {
            emit!(
                sink,
                ConnectionSuccess {
                    server_address: base_uri.host(),
                    server_port: base_uri.effective_port(),
                    scheme: base_uri.scheme().as_str(),
                    url_full: &base_uri,
                    protocol_version: protocol_version(&connection.connected()),
                    setup_duration_secs,
                    runtime: client_attributes.map(|attributes| attributes.runtime.clone()),
                    transport: client_attributes.map(|attributes| attributes.transport.clone()),
                    io: client_attributes.map(|attributes| attributes.io.clone()),
                    client_name: client_attributes.map(|attributes| attributes.client_name.clone()),
                }
            );

            return Ok(connection);
        }
        Ok(Err(error)) => error,
        Err(_timeout_error) => HttpError::other(
            format!(
                "server connection timeout, endpoint: {base_uri}, connection timeout(s): {}",
                connect_timeout.as_secs(),
            ),
            RecoveryInfo::retry(),
            LABEL_CONNECT,
        ),
    };

    emit!(
        sink,
        ConnectionError {
            server_address: base_uri.host(),
            server_port: base_uri.effective_port(),
            scheme: base_uri.scheme().as_str(),
            url_full: &base_uri,
            error_type: Text::from(collect_error_labels(&error).into_cow()),
            exception_message: Text::from(error.to_string()),
            setup_duration_secs,
            runtime: client_attributes.map(|attributes| attributes.runtime.clone()),
            transport: client_attributes.map(|attributes| attributes.transport.clone()),
            io: client_attributes.map(|attributes| attributes.io.clone()),
            client_name: client_attributes.map(|attributes| attributes.client_name.clone()),
        }
    );

    Err(error)
}

/// Emits `http.client.connection.abandoned` if the connection setup is dropped before its result.
struct ConnectionSetupGuard<'a> {
    base_uri: &'a BaseUri,
    sink: &'a Sink,
    client_attributes: Option<&'a ClientAttributes>,
    stopwatch: Stopwatch,
    context_transfer: Transfer,
    finished: bool,
}

impl<'a> ConnectionSetupGuard<'a> {
    fn new(base_uri: &'a BaseUri, clock: &Clock, sink: &'a Sink, client_attributes: Option<&'a ClientAttributes>) -> Self {
        Self {
            base_uri,
            sink,
            client_attributes,
            stopwatch: clock.stopwatch(),
            context_transfer: sink.transfer_context(),
            finished: false,
        }
    }

    fn finish(&mut self) -> f64 {
        self.finished = true;
        self.stopwatch.elapsed().as_secs_f64()
    }
}

impl Drop for ConnectionSetupGuard<'_> {
    fn drop(&mut self) {
        if self.finished || std::thread::panicking() {
            return;
        }
        let _enrichment = self.context_transfer.apply_current_thread();
        emit!(
            self.sink,
            ConnectionAbandoned {
                server_address: self.base_uri.host(),
                server_port: self.base_uri.effective_port(),
                scheme: self.base_uri.scheme().as_str(),
                url_full: self.base_uri,
                error_type: "abandoned",
                setup_duration_secs: self.stopwatch.elapsed().as_secs_f64(),
                runtime: self.client_attributes.map(|attributes| attributes.runtime.clone()),
                transport: self.client_attributes.map(|attributes| attributes.transport.clone()),
                io: self.client_attributes.map(|attributes| attributes.io.clone()),
                client_name: self.client_attributes.map(|attributes| attributes.client_name.clone()),
            }
        );
    }
}

fn verify_protocol_version(info: &Connected, base_uri: &BaseUri, versions: &[Version]) -> Result<()> {
    if versions.len() == 1 && !base_uri.is_https() {
        return Ok(());
    }

    let negotiated = negotiated_version(info);

    if !versions.contains(&negotiated) {
        return Err(HttpError::other(
            format!(
                "the connection was established with unsupported HTTP version: {negotiated:?}, supported versions are: {versions:?}, server: {base_uri}"
            ),
            RecoveryInfo::never(),
            LABEL_HTTP_VERSION_UNSUPPORTED,
        ));
    }

    Ok(())
}

fn negotiated_version(connected: &Connected) -> Version {
    if connected.is_negotiated_h2() {
        Version::HTTP_2
    } else {
        Version::HTTP_11
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::future::{pending, ready};

    use bytes::Bytes;
    use future_assert::FutureTestExt;
    use layered::Service as _;
    use observed::Severity;
    use observed_testing::{CapturedEvent, ExpectedEvent, TEST_ID, test_emitter};

    use super::*;
    use crate::testing::{FakeConnector, FakeStream, TestError, client_attributes};

    #[test]
    fn negotiated_version_defaults_to_http_11() {
        assert_eq!(negotiated_version(&Connected::new()), Version::HTTP_11);
    }

    #[test]
    fn negotiated_version_h2() {
        assert_eq!(negotiated_version(&Connected::new().negotiated_h2()), Version::HTTP_2);
    }

    #[test]
    fn verify_protocol_version_accepts_supported() {
        let base = BaseUri::from_static("https://example.com");
        let supported = vec![Version::HTTP_11, Version::HTTP_2];

        verify_protocol_version(&Connected::new(), &base, &supported).unwrap();
        verify_protocol_version(&Connected::new().negotiated_h2(), &base, &supported).unwrap();
    }

    #[test]
    fn verify_protocol_version_rejects_unsupported() {
        use seatbelt::{Recovery as _, RecoveryKind};

        let base = BaseUri::from_static("https://example.com");
        let supported = vec![Version::HTTP_2];

        let error = verify_protocol_version(&Connected::new(), &base, &supported).unwrap_err();

        assert_eq!(collect_error_labels(&error), LABEL_HTTP_VERSION_UNSUPPORTED);
        assert_eq!(error.recovery().kind(), RecoveryKind::Never);
    }

    #[test]
    fn verify_protocol_version_skipped_for_single_plaintext_version() {
        // Single supported version + plaintext: ALPN doesn't apply, so the check
        // is intentionally skipped (the server's response framing is what
        // ultimately validates the version).
        let base = BaseUri::from_static("http://example.com");
        let supported = vec![Version::HTTP_2];
        verify_protocol_version(&Connected::new(), &base, &supported).unwrap();
    }

    #[test]
    fn start_event_comes_before_success() {
        let clock = tick::ClockControl::new().auto_advance_timers(true).to_clock();
        let base = BaseUri::from_static("http://example.com");
        let connector = FakeConnector::new_success(Bytes::new(), clock.clone());

        let (result, events) = connect(&clock, base.clone(), connector.execute(base), Some(&client_attributes()));

        result.unwrap();
        assert_eq!(
            events,
            [
                ExpectedEvent::new("http.client.connection.start", Severity::Debug)
                    .body("connecting to a remote endpoint")
                    .dimension("fetch.runtime", "tokio")
                    .dimension("fetch.transport", "hyper")
                    .dimension("fetch.io", "test-io")
                    .dimension("http.client.name", "books")
                    .dimension("server.address", "example.com")
                    .dimension("server.port", 80_u16)
                    .dimension("url.full", "http://example.com/")
                    .dimension("url.scheme", "http"),
                ExpectedEvent::new("http.client.connection.success", Severity::Info)
                    .body("connected to server")
                    .dimension("fetch.runtime", "tokio")
                    .dimension("fetch.transport", "hyper")
                    .dimension("fetch.io", "test-io")
                    .dimension("http.client.connection.setup.duration", 0.0)
                    .dimension("http.client.name", "books")
                    .dimension("network.protocol.version", "1")
                    .dimension("server.address", "example.com")
                    .dimension("server.port", 80_u16)
                    .dimension("url.full", "http://example.com/")
                    .dimension("url.scheme", "http")
                    .metric(),
            ]
        );
    }

    #[test]
    fn error_event_has_server_fields_label_and_message() {
        let clock = tick::ClockControl::new().auto_advance_timers(true).to_clock();
        let base = BaseUri::from_static("https://example.com:8443");
        let connector = FakeConnector::new_connect_failure(TestError::new("connection refused"), clock.clone());

        let (result, events) = connect(&clock, base.clone(), connector.execute(base), Some(&client_attributes()));

        result.unwrap_err();
        assert_eq!(
            events,
            [
                ExpectedEvent::new("http.client.connection.start", Severity::Debug)
                    .body("connecting to a remote endpoint")
                    .dimension("fetch.runtime", "tokio")
                    .dimension("fetch.transport", "hyper")
                    .dimension("fetch.io", "test-io")
                    .dimension("http.client.name", "books")
                    .dimension("server.address", "example.com")
                    .dimension("server.port", 8443_u16)
                    .dimension("url.full", "https://example.com:8443/")
                    .dimension("url.scheme", "https"),
                ExpectedEvent::new("http.client.connection.error", Severity::Warn)
                    .body("server connection failed")
                    .dimension("error.type", "connect")
                    .dimension("exception.message", "connection refused")
                    .dimension("fetch.runtime", "tokio")
                    .dimension("fetch.transport", "hyper")
                    .dimension("fetch.io", "test-io")
                    .dimension("http.client.connection.setup.duration", 0.0)
                    .dimension("http.client.name", "books")
                    .dimension("server.address", "example.com")
                    .dimension("server.port", 8443_u16)
                    .dimension("url.full", "https://example.com:8443/")
                    .dimension("url.scheme", "https")
                    .metric(),
            ]
        );
    }

    #[test]
    fn connect_failure_and_timeout_both_emit_errors() {
        use seatbelt::{Recovery, RecoveryKind};

        let clock = tick::ClockControl::new().auto_advance_timers(true).to_clock();
        let base = BaseUri::from_static("https://example.test");
        let start = || {
            ExpectedEvent::new("http.client.connection.start", Severity::Debug)
                .body("connecting to a remote endpoint")
                .dimension("server.address", "example.test")
                .dimension("server.port", 443_u16)
                .dimension("url.full", "https://example.test/")
                .dimension("url.scheme", "https")
        };

        let (failure, failure_events) = connect(&clock, base.clone(), ready(Err(HttpError::unavailable("failure-marker"))), None);
        let (timeout, timeout_events) = connect(&clock, base, pending(), None);
        let timeout = timeout.unwrap_err();

        assert_eq!(timeout.recovery().kind(), RecoveryKind::Retry);
        assert_eq!(
            [failure.unwrap_err().to_string(), timeout.to_string()],
            [
                "failure-marker",
                "server connection timeout, endpoint: https://example.test/, connection timeout(s): 2",
            ]
        );
        assert_eq!(
            failure_events,
            [
                start(),
                ExpectedEvent::new("http.client.connection.error", Severity::Warn)
                    .body("server connection failed")
                    .dimension("error.type", "unavailable")
                    .dimension("exception.message", "failure-marker")
                    .dimension("http.client.connection.setup.duration", 0.0)
                    .dimension("server.address", "example.test")
                    .dimension("server.port", 443_u16)
                    .dimension("url.full", "https://example.test/")
                    .dimension("url.scheme", "https")
                    .metric(),
            ]
        );
        assert_eq!(
            timeout_events,
            [
                start(),
                ExpectedEvent::new("http.client.connection.error", Severity::Warn)
                    .body("server connection failed")
                    .dimension("error.type", "connect")
                    .dimension(
                        "exception.message",
                        "server connection timeout, endpoint: https://example.test/, connection timeout(s): 2"
                    )
                    .dimension("http.client.connection.setup.duration", 2.0)
                    .dimension("server.address", "example.test")
                    .dimension("server.port", 443_u16)
                    .dimension("url.full", "https://example.test/")
                    .dimension("url.scheme", "https")
                    .metric(),
            ]
        );
    }

    #[test]
    /// Verifies that abandoning setup forwards the I/O label independently of the runtime label.
    fn abandoned_setup_preserves_distinct_io_attribute() {
        let clock_control = tick::ClockControl::new();
        let clock = clock_control.to_clock();
        let base_uri = BaseUri::from_static("https://example.test");
        let client_attributes = client_attributes();
        let (sink, processor) = test_emitter(TEST_ID);
        let mut setup = Box::pin(connect_with_timeout(
            pending::<Result<FakeStream>>(),
            base_uri,
            &clock,
            Duration::from_secs(2),
            &sink,
            Some(&client_attributes),
        ));

        setup.as_mut().unwrap_pending();
        drop(setup);

        assert_eq!(
            processor.events(),
            [
                ExpectedEvent::new("http.client.connection.start", Severity::Debug)
                    .body("connecting to a remote endpoint")
                    .dimension("fetch.runtime", "tokio")
                    .dimension("fetch.transport", "hyper")
                    .dimension("fetch.io", "test-io")
                    .dimension("http.client.name", "books")
                    .dimension("server.address", "example.test")
                    .dimension("server.port", 443_u16)
                    .dimension("url.full", "https://example.test/")
                    .dimension("url.scheme", "https"),
                ExpectedEvent::new("http.client.connection.abandoned", Severity::Warn)
                    .body("server connection abandoned")
                    .dimension("error.type", "abandoned")
                    .dimension("fetch.runtime", "tokio")
                    .dimension("fetch.transport", "hyper")
                    .dimension("fetch.io", "test-io")
                    .dimension("http.client.connection.setup.duration", 0.0)
                    .dimension("http.client.name", "books")
                    .dimension("server.address", "example.test")
                    .dimension("server.port", 443_u16)
                    .dimension("url.full", "https://example.test/")
                    .dimension("url.scheme", "https")
                    .metric(),
            ]
        );
    }

    #[test]
    fn client_connector_execute_rejects_unsupported_version() {
        use seatbelt::{Recovery as _, RecoveryKind};

        crate::testing::run_async(async {
            let clock = tick::ClockControl::new().auto_advance_timers(true).to_clock();
            let connector = FakeConnector::new_success(Bytes::new(), clock.clone());
            // Plaintext + multiple required versions: protocol verification runs.
            let cc: ClientConnector<FakeConnector, crate::testing::FakeStream> = ClientConnector::new(
                connector,
                clock,
                Duration::from_secs(5),
                vec![Version::HTTP_2, Version::HTTP_3],
                Sink::noop(),
                None,
                PoolIndex::new(0),
                ConnectionLifetime::unlimited(),
            );
            let err = cc
                .execute(BaseUri::from_static("https://example.com"))
                .await
                .expect_err("HTTP/1.1 should be rejected");
            assert_eq!(collect_error_labels(&err), LABEL_HTTP_VERSION_UNSUPPORTED);
            assert_eq!(err.recovery().kind(), RecoveryKind::Never);

            let _ = Bytes::new();
        });
    }

    /// Runs `connect_with_timeout` for `future` with a connect timeout of 2 seconds, and returns its result and the
    /// events that it emitted.
    fn connect(
        clock: &Clock,
        base_uri: BaseUri,
        future: impl Future<Output = Result<FakeStream>>,
        client_attributes: Option<&ClientAttributes>,
    ) -> (Result<FakeStream>, Vec<CapturedEvent>) {
        let (sink, processor) = test_emitter(TEST_ID);
        let result = futures::executor::block_on(connect_with_timeout(
            future,
            base_uri,
            clock,
            Duration::from_secs(2),
            &sink,
            client_attributes,
        ));
        (result, processor.events())
    }
}
