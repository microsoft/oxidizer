// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::future::poll_fn;
use std::io;
use std::net::{SocketAddr, ToSocketAddrs};
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use arty::task::Scheduler;
use arty_mio::{MioContext, Registered};
use fetch_options::SocketOptions;
use http::uri::Scheme;
use http_extensions::{HttpError, Result};
use layered::Service;
use mio::Interest;
use mio::net::TcpStream;
use seatbelt::RecoveryInfo;
use socket2::SockRef;
use templated_uri::BaseUri;
use tick::Clock;

use crate::MioStream;
use crate::error::{
    AttemptFailure, AttemptPhase, LABEL_DNS, LABEL_RUNTIME, LABEL_SCHEME_NOT_ALLOWED, NoSocketAddresses, UnsupportedScheme,
    connect_failures, io_error, unavailable,
};
use crate::stream::registration_closed;

/// Gives the first connection attempt a brief chance to progress before the
/// connector starts another address attempt.
///
/// This is an initial conservative policy chosen to limit needless parallel
/// connection attempts without allowing a slow address to delay fallback.
/// Change it only with measured endpoint-latency evidence.
const HAPPY_EYEBALLS_DELAY: Duration = Duration::from_millis(300);

/// Resolves an endpoint host into addresses for connection attempts.
trait Resolver {
    fn resolve(&self, host: String, port: u16) -> impl Future<Output = Result<Vec<SocketAddr>>> + Send + 'static;
}

/// Starts one connection attempt and exposes a single-stream result.
trait Dialer {
    /// Stream returned by a successful connection attempt.
    type Stream;
    /// Unpinned connection future stored in the attempt set.
    type Future: Future<Output = std::result::Result<Self::Stream, AttemptFailure>> + Send + Unpin + 'static;

    fn connect(&self, address: SocketAddr) -> Self::Future;
}

/// Configuration for [`MioConnector`].
#[derive(Clone, Debug, Default)]
#[non_exhaustive]
pub struct MioConnectorOptions {
    /// Socket settings for every outbound TCP connection.
    pub socket: SocketOptions,
}

impl MioConnectorOptions {
    /// Sets the socket settings for every outbound TCP connection.
    #[must_use]
    pub fn socket(mut self, socket: SocketOptions) -> Self {
        self.socket = socket;
        self
    }
}

/// A cloneable service that opens Arty Mio TCP streams for Hyper.
///
/// Construct and use the connector on its intended Arty worker. A context
/// clone retained by the connector can fall back to its original driver, but
/// new registration prefers the calling worker's driver. Existing streams keep
/// their original registration.
///
/// The connector accepts `http` and `https` endpoint addresses. It returns a
/// raw TCP stream for either scheme. It does not create an already-secured
/// HTTPS connection. Apply TLS in the layer above this connector.
///
/// The connector can request receive and send buffer sizes and `TCP_NODELAY`.
/// Socket options default to the operating system behavior when the caller
/// does not set them.
#[derive(Clone, Debug)]
pub struct MioConnector {
    /// Mio context used to register each new stream.
    context: MioContext,
    /// Arty task scheduler used for blocking name resolution.
    scheduler: Scheduler,
    /// Runtime clock used to time parallel connection starts.
    clock: Clock,
    /// Socket configuration applied to every outbound connection.
    options: MioConnectorOptions,
}

impl MioConnector {
    /// Creates a connector for one Arty worker.
    #[must_use]
    pub const fn new(context: MioContext, scheduler: Scheduler, clock: Clock, options: MioConnectorOptions) -> Self {
        Self {
            context,
            scheduler,
            clock,
            options,
        }
    }
}

impl Service<BaseUri> for MioConnector {
    type Out = Result<MioStream>;

    async fn execute(&self, input: BaseUri) -> Self::Out {
        validate_scheme(&input)?;
        let port = input.try_effective_port()?;
        connect_with(
            &self.clock,
            input.host().to_owned(),
            port,
            &SystemResolver {
                scheduler: self.scheduler.clone(),
            },
            &MioDialer {
                context: self.context.clone(),
                options: self.options.socket,
            },
        )
        .await
    }
}

fn validate_scheme(input: &BaseUri) -> Result<()> {
    let scheme = input.scheme();
    if scheme == &Scheme::HTTP || scheme == &Scheme::HTTPS {
        return Ok(());
    }

    Err(HttpError::other(
        UnsupportedScheme::new(scheme.to_string()),
        RecoveryInfo::never(),
        LABEL_SCHEME_NOT_ALLOWED,
    ))
}

async fn connect_with<R, D>(clock: &Clock, host: String, port: u16, resolver: &R, dialer: &D) -> Result<D::Stream>
where
    R: Resolver + Sync,
    D: Dialer + Sync,
    D::Stream: Send,
{
    let addresses = resolver.resolve(host, port).await?;
    race_connections(clock, addresses, dialer).await
}

#[derive(Clone)]
/// Moves blocking system name resolution off the Arty async worker.
struct SystemResolver {
    /// Arty task scheduler used to run blocking name resolution.
    scheduler: Scheduler,
}

impl Resolver for SystemResolver {
    fn resolve(&self, host: String, port: u16) -> impl Future<Output = Result<Vec<SocketAddr>>> + Send + 'static {
        let scheduler = self.scheduler.clone();
        async move {
            let result = scheduler
                .spawn_blocking(move || {
                    let addresses = (host.as_str(), port).to_socket_addrs()?.collect::<Vec<_>>();
                    if addresses.is_empty() {
                        return Err(io::Error::new(io::ErrorKind::AddrNotAvailable, NoSocketAddresses::new()));
                    }
                    Ok(order_addresses(addresses))
                })
                .await
                .map_err(|error| unavailable(error, LABEL_RUNTIME))?;

            result.map_err(|error| io_error(error, LABEL_DNS))
        }
    }
}

fn order_addresses(addresses: Vec<SocketAddr>) -> Vec<SocketAddr> {
    let mut unique = Vec::with_capacity(addresses.len());
    for address in addresses {
        if !unique.contains(&address) {
            unique.push(address);
        }
    }

    let prefer_ipv6 = unique.first().is_some_and(SocketAddr::is_ipv6);
    let mut ipv4 = unique.iter().copied().filter(SocketAddr::is_ipv4);
    let mut ipv6 = unique.iter().copied().filter(SocketAddr::is_ipv6);
    let mut ordered = Vec::with_capacity(unique.len());

    loop {
        let first = if prefer_ipv6 { ipv6.next() } else { ipv4.next() };
        let second = if prefer_ipv6 { ipv4.next() } else { ipv6.next() };
        if first.is_none() && second.is_none() {
            break;
        }
        ordered.extend(first);
        ordered.extend(second);
    }

    ordered
}

async fn race_connections<D>(clock: &Clock, addresses: Vec<SocketAddr>, dialer: &D) -> Result<D::Stream>
where
    D: Dialer + Sync,
    D::Stream: Send,
{
    if addresses.is_empty() {
        return Err(io_error(
            io::Error::new(io::ErrorKind::AddrNotAvailable, NoSocketAddresses::new()),
            LABEL_DNS,
        ));
    }

    let mut attempts = Attempts::new(addresses.len());
    let mut failures = std::iter::repeat_with(|| None)
        .take(addresses.len())
        .collect::<Vec<Option<AttemptFailure>>>();
    let mut next = 0;

    launch(&mut attempts, next, addresses[next], dialer);
    next += 1;
    let mut delay = clock.delay(HAPPY_EYEBALLS_DELAY);

    loop {
        if next == addresses.len() {
            let Some((index, result)) = attempts.next().await else {
                return Err(finish_failures(failures));
            };
            match result {
                Ok(stream) => return Ok(stream),
                Err(error) => failures[index] = Some(error),
            }
            continue;
        }

        let attempt = poll_fn(|cx| {
            if let Poll::Ready(attempt) = attempts.poll_next(cx) {
                return Poll::Ready(attempt);
            }
            if Pin::new(&mut delay).poll(cx).is_ready() {
                return Poll::Ready(None);
            }
            Poll::Pending
        })
        .await;

        if let Some((index, result)) = attempt {
            match result {
                Ok(stream) => return Ok(stream),
                Err(error) => {
                    failures[index] = Some(error);
                    launch(&mut attempts, next, addresses[next], dialer);
                    next += 1;
                    delay = clock.delay(HAPPY_EYEBALLS_DELAY);
                }
            }
        } else {
            launch(&mut attempts, next, addresses[next], dialer);
            next += 1;
            delay = clock.delay(HAPPY_EYEBALLS_DELAY);
        }
    }
}

fn launch<D>(attempts: &mut Attempts<D::Stream, D::Future>, index: usize, address: SocketAddr, dialer: &D)
where
    D: Dialer,
{
    // `race_connections` creates one slot per address and only passes values
    // from the bounded `next < addresses.len()` sequence.
    attempts.insert(index, dialer.connect(address));
}

#[derive(Clone)]
/// Creates Mio TCP connection futures with the connector's worker state.
struct MioDialer {
    /// Worker-bound context that registers connected sockets.
    context: MioContext,
    /// Socket configuration copied into each connection attempt.
    options: SocketOptions,
}

impl Dialer for MioDialer {
    type Stream = MioStream;
    type Future = MioConnectFuture;

    fn connect(&self, address: SocketAddr) -> Self::Future {
        MioConnectFuture {
            address,
            options: self.options,
            state: MioConnectState::Start(self.context.clone()),
        }
    }
}

/// Drives one nonblocking TCP connection from creation to ready stream.
struct MioConnectFuture {
    /// Resolved address attempted by this future.
    address: SocketAddr,
    /// Socket options applied before and after connection completion.
    options: SocketOptions,
    /// Current ownership state of the connection attempt.
    state: MioConnectState,
}

/// Ownership states of one Mio connection future.
enum MioConnectState {
    /// Context available to create and register a new socket.
    Start(MioContext),
    /// Registered socket awaiting connection completion.
    Connecting(Registered<TcpStream>),
    /// Terminal state that prevents a completed future from running again.
    Done,
}

impl Future for MioConnectFuture {
    type Output = std::result::Result<MioStream, AttemptFailure>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        if matches!(this.state, MioConnectState::Start(_)) {
            let MioConnectState::Start(context) = std::mem::replace(&mut this.state, MioConnectState::Done) else {
                return Poll::Ready(Err(completed_dial_error(this.address)));
            };
            let stream = match TcpStream::connect(this.address) {
                Ok(stream) => stream,
                Err(error) => return Poll::Ready(Err(AttemptFailure::from_io(this.address, AttemptPhase::Connect, error))),
            };
            if let Err(error) = apply_buffer_options(&stream, this.options) {
                return Poll::Ready(Err(AttemptFailure::from_io(this.address, AttemptPhase::SocketOption, error)));
            }
            let registration = match context.register(stream, Interest::READABLE | Interest::WRITABLE) {
                Ok(registration) => registration,
                Err(error) => return Poll::Ready(Err(AttemptFailure::from_registration(this.address, error))),
            };
            this.state = MioConnectState::Connecting(registration);
        }

        let MioConnectState::Connecting(registration) = &this.state else {
            return Poll::Ready(Err(completed_dial_error(this.address)));
        };
        match poll_complete_connect(registration, cx) {
            Poll::Ready(Ok(())) => {}
            Poll::Ready(Err(error)) => {
                this.state = MioConnectState::Done;
                return Poll::Ready(Err(AttemptFailure::from_io(this.address, AttemptPhase::Connect, error)));
            }
            Poll::Pending => return Poll::Pending,
        }

        if let Some(no_delay) = this.options.no_delay
            && let Err(error) = registration
                .source()
                .map_err(registration_closed)
                .and_then(|source| source.set_nodelay(no_delay))
        {
            this.state = MioConnectState::Done;
            return Poll::Ready(Err(AttemptFailure::from_io(this.address, AttemptPhase::SocketOption, error)));
        }

        let MioConnectState::Connecting(registration) = std::mem::replace(&mut this.state, MioConnectState::Done) else {
            return Poll::Ready(Err(completed_dial_error(this.address)));
        };
        Poll::Ready(Ok(MioStream::new(registration)))
    }
}

fn completed_dial_error(address: SocketAddr) -> AttemptFailure {
    AttemptFailure::from_completed_dial(address)
}

fn apply_buffer_options(stream: &TcpStream, options: SocketOptions) -> io::Result<()> {
    let socket = SockRef::from(stream);
    if let Some(size) = options.receive_buffer_size {
        socket.set_recv_buffer_size(size as usize)?;
    }
    if let Some(size) = options.send_buffer_size {
        socket.set_send_buffer_size(size as usize)?;
    }
    Ok(())
}

fn poll_complete_connect(registration: &Registered<TcpStream>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
    loop {
        match registration.poll_write_ready(context) {
            Poll::Ready(Ok(())) => {}
            Poll::Ready(Err(error)) => return Poll::Ready(Err(registration_closed(error))),
            Poll::Pending => return Poll::Pending,
        }

        loop {
            let source = match registration.source() {
                Ok(source) => source,
                Err(error) => return Poll::Ready(Err(registration_closed(error))),
            };
            let connect_error = match source.take_error() {
                Ok(None) => None,
                Ok(Some(error)) | Err(error) => Some(error),
            };
            if let Some(error) = connect_error {
                match connect_error_action(&error) {
                    ConnectErrorAction::Retry => continue,
                    ConnectErrorAction::Wait => break,
                    ConnectErrorAction::Fail => return Poll::Ready(Err(error)),
                }
            }

            match source.peer_addr() {
                Ok(_) => return Poll::Ready(Ok(())),
                Err(error) => match connect_error_action(&error) {
                    ConnectErrorAction::Retry => {}
                    ConnectErrorAction::Wait => break,
                    ConnectErrorAction::Fail => return Poll::Ready(Err(error)),
                },
            }
        }
    }
}

#[derive(Debug, Eq, PartialEq)]
/// Classifies how a transient or failed connect operation should continue.
enum ConnectErrorAction {
    /// Retry the connection check without waiting for new readiness.
    Retry,
    /// Wait for another write-readiness signal.
    Wait,
    /// Complete the connection attempt with the current error.
    Fail,
}

fn connect_error_action(error: &io::Error) -> ConnectErrorAction {
    if error.kind() == io::ErrorKind::Interrupted {
        ConnectErrorAction::Retry
    } else if is_connect_pending(error) {
        ConnectErrorAction::Wait
    } else {
        ConnectErrorAction::Fail
    }
}

fn is_connect_pending(error: &io::Error) -> bool {
    matches!(error.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::NotConnected) || is_in_progress(error)
}

#[cfg(unix)]
fn is_in_progress(error: &io::Error) -> bool {
    error.raw_os_error() == Some(libc::EINPROGRESS)
}

#[cfg(windows)]
fn is_in_progress(error: &io::Error) -> bool {
    const WSAEINPROGRESS: i32 = 10_036;
    error.raw_os_error() == Some(WSAEINPROGRESS)
}

#[cfg(not(any(unix, windows)))]
const fn is_in_progress(_error: &io::Error) -> bool {
    false
}

fn finish_failures(failures: Vec<Option<AttemptFailure>>) -> HttpError {
    connect_failures(failures.into_iter().flatten().collect())
}

/// Stores one future per resolved address until it succeeds or fails.
struct Attempts<T, F> {
    /// Indexed futures aligned with the addresses in resolution order.
    slots: Vec<Option<F>>,
    /// Number of futures that still can produce a terminal result.
    active: usize,
    /// Carries the stream type through the collection's state type.
    _stream: std::marker::PhantomData<fn() -> T>,
}

impl<T, F> Attempts<T, F>
where
    F: Future<Output = std::result::Result<T, AttemptFailure>> + Unpin,
{
    fn new(capacity: usize) -> Self {
        Self {
            slots: std::iter::repeat_with(|| None).take(capacity).collect(),
            active: 0,
            _stream: std::marker::PhantomData,
        }
    }

    fn insert(&mut self, index: usize, future: F) {
        // The caller supplies one launch index for each allocated slot. That
        // index never reaches the number of addresses because the race checks
        // `next < addresses.len()` before every launch.
        self.slots[index] = Some(future);
        self.active += 1;
    }

    async fn next(&mut self) -> Option<(usize, std::result::Result<T, AttemptFailure>)> {
        poll_fn(|cx| self.poll_next(cx)).await
    }

    fn poll_next(&mut self, cx: &mut Context<'_>) -> Poll<Option<(usize, std::result::Result<T, AttemptFailure>)>> {
        if self.active == 0 {
            return Poll::Ready(None);
        }

        for (index, slot) in self.slots.iter_mut().enumerate() {
            let Some(future) = slot else {
                continue;
            };
            if let Poll::Ready(result) = Pin::new(future).poll(cx) {
                *slot = None;
                self.active -= 1;
                return Poll::Ready(Some((index, result)));
            }
        }

        Poll::Pending
    }
}

#[cfg(feature = "benchmark")]
#[doc(hidden)]
pub mod benchmark {
    use std::net::SocketAddr;
    use std::pin::{Pin, pin};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::task::{Context, Poll, Waker};
    use std::time::Duration;
    use std::{fmt, io};

    use http_extensions::Result;
    use tick::{Clock, ClockControl};

    use super::{AttemptFailure, AttemptPhase, Dialer, Resolver, connect_with, order_addresses};

    /// A deterministic connector path for benchmarks.
    #[derive(Clone, Copy, Debug)]
    pub enum Scenario {
        /// One address succeeds.
        OneAddress,
        /// The first of two addresses succeeds.
        TwoAddressesFirstSuccess,
        /// The second address starts after the 300 ms delay.
        DelayedSecondLaunch,
        /// The first address fails and the second address succeeds.
        FastFailureThenSuccess,
        /// Both addresses fail.
        AllFailures,
    }

    impl Scenario {
        const fn scripts(self) -> &'static [AttemptScript] {
            match self {
                Self::OneAddress | Self::TwoAddressesFirstSuccess => &[AttemptScript::Success],
                Self::DelayedSecondLaunch => &[AttemptScript::Pending, AttemptScript::Success],
                Self::FastFailureThenSuccess => &[AttemptScript::Failure, AttemptScript::Success],
                Self::AllFailures => &[AttemptScript::Failure, AttemptScript::Failure],
            }
        }

        fn addresses(self) -> Vec<SocketAddr> {
            let mut addresses = vec![SocketAddr::from(([192, 0, 2, 1], 443))];
            if !matches!(self, Self::OneAddress) {
                addresses.push(SocketAddr::from(([0x2001, 0xdb8, 0, 0, 0, 0, 0, 1], 443)));
            }
            addresses
        }

        const fn needs_delay_advance(self) -> bool {
            matches!(self, Self::DelayedSecondLaunch)
        }

        const fn pending_diagnostic(self) -> &'static str {
            match self {
                Self::OneAddress | Self::TwoAddressesFirstSuccess => "attempt 0 is scripted to succeed immediately",
                Self::FastFailureThenSuccess => {
                    "attempt 0 is scripted to fail immediately, launching attempt 1, which is scripted to succeed immediately"
                }
                Self::AllFailures => {
                    "attempt 0 is scripted to fail immediately, launching attempt 1, which is scripted to fail immediately"
                }
                Self::DelayedSecondLaunch => "the 300 ms Happy Eyeballs delay launches attempt 1, which is scripted to succeed immediately",
            }
        }
    }

    /// Prepared state for one connector benchmark operation.
    pub struct Harness {
        /// Identifies the deterministic connection path exercised by the operation.
        scenario: Scenario,
        /// Advances the fake clock used by the delayed-launch scenario.
        control: ClockControl,
        /// Supplies the connector with deterministic time.
        clock: Clock,
        /// Produces addresses for the selected scenario without network access.
        resolver: ScriptedResolver,
        /// Produces connection attempts for the selected scenario.
        dialer: ScriptedDialer,
    }

    impl fmt::Debug for Harness {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.debug_struct("Harness").field("scenario", &self.scenario).finish_non_exhaustive()
        }
    }

    impl Harness {
        /// Prepares one benchmark operation.
        #[must_use]
        pub fn new(scenario: Scenario) -> Self {
            let control = ClockControl::new();
            Self {
                scenario,
                clock: control.to_clock(),
                control,
                resolver: ScriptedResolver { scenario },
                dialer: ScriptedDialer {
                    scripts: scenario.scripts(),
                    launches: AtomicUsize::new(0),
                },
            }
        }
    }

    /// The retained output from one connector benchmark operation.
    pub struct Output {
        /// Keeps the benchmark input and its collaborators alive through measurement.
        harness: Harness,
        /// Records whether the connector completed successfully.
        result: Result<usize>,
        /// Records the number of attempts started by the connector.
        launches: usize,
    }

    impl fmt::Debug for Output {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.debug_struct("Output")
                .field("harness", &self.harness)
                .field("result", &self.result)
                .field("launches", &self.launches)
                .finish()
        }
    }

    impl Output {
        /// Returns the number of address attempts that started.
        #[must_use]
        pub const fn launches(&self) -> usize {
            self.launches
        }

        /// Returns true when the connector succeeded.
        #[must_use]
        pub const fn succeeded(&self) -> bool {
            self.result.is_ok()
        }

        /// Keeps the prepared state alive until after measurement.
        pub fn retain(self) {
            std::hint::black_box(self.harness);
            let _ = std::hint::black_box(self.result);
        }
    }

    /// Runs one deterministic connector benchmark operation.
    #[must_use]
    #[expect(clippy::panic, reason = "benchmark scripts fail fast when production behavior changes")]
    pub fn run(harness: Harness) -> Output {
        let scenario = harness.scenario;
        let result = {
            let future = connect_with(
                &harness.clock,
                "benchmark.invalid".to_owned(),
                443,
                &harness.resolver,
                &harness.dialer,
            );
            // Stack-pin to keep benchmark allocations limited to the connector.
            let mut future = pin!(future);
            match poll(future.as_mut()) {
                Poll::Ready(output) => output,
                Poll::Pending if harness.scenario.needs_delay_advance() => {
                    harness.control.advance(Duration::from_millis(300));
                    expect_ready(scenario, poll(future.as_mut()))
                }
                Poll::Pending => panic!(
                    "scenario {scenario:?} remained pending even though {}",
                    scenario.pending_diagnostic()
                ),
            }
        };

        let launches = harness.dialer.launches.load(Ordering::Relaxed);
        Output { harness, result, launches }
    }

    fn poll<F: Future>(future: Pin<&mut F>) -> Poll<F::Output> {
        future.poll(&mut Context::from_waker(Waker::noop()))
    }

    #[expect(clippy::panic, reason = "benchmark scripts fail fast when production behavior changes")]
    fn expect_ready<T>(scenario: Scenario, poll: Poll<T>) -> T {
        match poll {
            Poll::Ready(value) => value,
            Poll::Pending => panic!(
                "scenario {scenario:?} remained pending after advancing its 300 ms launch timer even though {}",
                scenario.pending_diagnostic()
            ),
        }
    }

    /// Resolves benchmark host names from the selected scenario.
    struct ScriptedResolver {
        /// Selects the ordered addresses returned by the resolver.
        scenario: Scenario,
    }

    impl Resolver for ScriptedResolver {
        fn resolve(&self, _host: String, _port: u16) -> impl Future<Output = Result<Vec<SocketAddr>>> + Send + 'static {
            let scenario = self.scenario;
            async move { Ok(order_addresses(scenario.addresses())) }
        }
    }

    /// Describes the result of one deterministic benchmark attempt.
    #[derive(Clone, Copy, Debug)]
    enum AttemptScript {
        /// Keeps the attempt pending until the connector cancels it.
        Pending,
        /// Completes the attempt successfully.
        Success,
        /// Completes the attempt with a connection failure.
        Failure,
    }

    /// Starts benchmark attempts in the order defined by the scenario.
    struct ScriptedDialer {
        /// Defines the result of each attempt in launch order.
        scripts: &'static [AttemptScript],
        /// Counts launched attempts so the benchmark can report connector behavior.
        launches: AtomicUsize,
    }

    impl Dialer for ScriptedDialer {
        type Stream = usize;
        type Future = ScriptedAttempt;

        #[expect(
            clippy::panic,
            reason = "benchmark scripts fail fast when connector launches exceed the scenario definition"
        )]
        fn connect(&self, address: SocketAddr) -> Self::Future {
            let index = self.launches.fetch_add(1, Ordering::Relaxed);
            let script = *self.scripts.get(index).unwrap_or_else(|| {
                panic!(
                    "the scenario contains only {} scripts and cannot launch attempt {index} for {address}",
                    self.scripts.len()
                )
            });
            ScriptedAttempt { address, index, script }
        }
    }

    /// Represents one in-progress connection in a benchmark scenario.
    struct ScriptedAttempt {
        /// Supplies the address recorded in failed-attempt diagnostics.
        address: SocketAddr,
        /// Identifies the successful stream returned by this attempt.
        index: usize,
        /// Selects the future state returned when this attempt is polled.
        script: AttemptScript,
    }

    impl Future for ScriptedAttempt {
        type Output = std::result::Result<usize, AttemptFailure>;

        fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Self::Output> {
            match self.script {
                AttemptScript::Pending => Poll::Pending,
                AttemptScript::Success => Poll::Ready(Ok(self.index)),
                AttemptScript::Failure => Poll::Ready(Err(AttemptFailure::from_io(
                    self.address,
                    AttemptPhase::Connect,
                    io::Error::from(io::ErrorKind::ConnectionRefused),
                ))),
            }
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::task::Waker;

    use future_assert::FutureTestExt as _;
    use ohno::Labeled as _;
    use seatbelt::{Recovery as _, RecoveryKind};
    use tick::ClockControl;

    use super::*;

    #[test]
    fn address_order_interleaves_families_and_removes_duplicates() {
        let v4_a = "127.0.0.1:80".parse().unwrap();
        let v4_b = "127.0.0.2:80".parse().unwrap();
        let v6_a = "[::1]:80".parse().unwrap();
        let v6_b = "[::2]:80".parse().unwrap();

        assert_eq!(order_addresses(vec![v6_a, v6_b, v4_a, v4_b, v6_a]), vec![v6_a, v4_a, v6_b, v4_b]);
        assert_eq!(order_addresses(vec![v4_a, v4_b, v6_a, v6_b, v4_a]), vec![v4_a, v6_a, v4_b, v6_b]);
    }

    #[test]
    fn connect_pending_recognizes_platform_in_progress() {
        #[cfg(unix)]
        let error = io::Error::from_raw_os_error(libc::EINPROGRESS);
        #[cfg(windows)]
        let error = io::Error::from_raw_os_error(10_036);
        #[cfg(not(any(unix, windows)))]
        let error = io::Error::from(io::ErrorKind::WouldBlock);

        assert_eq!(connect_error_action(&error), ConnectErrorAction::Wait);
        assert_eq!(
            connect_error_action(&io::Error::from(io::ErrorKind::NotConnected)),
            ConnectErrorAction::Wait
        );
        assert_eq!(
            connect_error_action(&io::Error::from(io::ErrorKind::Interrupted)),
            ConnectErrorAction::Retry
        );
        assert_eq!(
            connect_error_action(&io::Error::from(io::ErrorKind::ConnectionRefused)),
            ConnectErrorAction::Fail
        );
    }

    #[test]
    fn resolver_seam_returns_scripted_addresses_without_dns() {
        let expected = vec!["192.0.2.1:443".parse().unwrap(), "[2001:db8::1]:443".parse().unwrap()];
        let resolver = ScriptedResolver::success(expected.clone());

        assert_eq!(resolver.resolve("unused.invalid".to_owned(), 443).unwrap_ready().unwrap(), expected);
        assert_eq!(resolver.calls(), vec![("unused.invalid".to_owned(), 443)]);
    }

    #[test]
    fn happy_eyeballs_launches_second_address_after_300_ms() {
        let first = ManualAttempt::new(AttemptPhase::Connect);
        let dialer = ScriptedDialer::new(vec![AttemptScript::Pending(first.future()), AttemptScript::Success("second")]);
        let control = ClockControl::new();
        let clock = control.to_clock();
        let addresses = addresses();
        let mut future = std::pin::pin!(race_connections(&clock, addresses.clone(), &dialer));

        assert!(poll(future.as_mut()).is_pending());
        assert_eq!(dialer.launches(), vec![addresses[0]]);

        control.advance(Duration::from_millis(299));
        assert!(poll(future.as_mut()).is_pending());
        assert_eq!(dialer.launches(), vec![addresses[0]]);

        control.advance(Duration::from_millis(1));
        assert_eq!(poll(future.as_mut()).unwrap_ready().unwrap(), "second");
        assert_eq!(dialer.launches(), addresses);
        assert_eq!(first.dropped(), 1, "the losing attempt must be cancelled");
    }

    #[test]
    fn fast_failure_launches_next_address_without_waiting() {
        let dialer = ScriptedDialer::new(vec![
            AttemptScript::Failure(AttemptPhase::Connect, io::ErrorKind::ConnectionRefused),
            AttemptScript::Success("second"),
        ]);
        let clock = ClockControl::new().to_clock();

        assert_eq!(race_connections(&clock, addresses(), &dialer).unwrap_ready().unwrap(), "second");
        assert_eq!(dialer.launches().len(), 2);
    }

    #[test]
    fn all_address_failures_keep_last_recovery_and_connect_label() {
        let dialer = ScriptedDialer::new(vec![
            AttemptScript::Failure(AttemptPhase::Registration, io::ErrorKind::BrokenPipe),
            AttemptScript::Failure(AttemptPhase::Connect, io::ErrorKind::NetworkUnreachable),
        ]);
        let clock = ClockControl::new().to_clock();
        let error = race_connections(&clock, addresses(), &dialer).unwrap_ready().unwrap_err();

        assert_eq!(error.label().as_str(), "connect");
        assert_eq!(error.recovery().kind(), RecoveryKind::Unavailable);
        assert!(error.to_string().contains("all 2 connection attempts failed"));
    }

    #[test]
    fn dropping_registration_and_connect_attempts_cleans_them_up() {
        for phase in [AttemptPhase::Registration, AttemptPhase::Connect] {
            let attempt = ManualAttempt::new(phase.clone());
            let dialer = ScriptedDialer::new(vec![AttemptScript::Pending(attempt.future())]);
            let clock = ClockControl::new().to_clock();
            let mut future = Box::pin(race_connections(&clock, vec![addresses()[0]], &dialer));

            assert!(poll(future.as_mut()).is_pending());
            drop(future);
            assert_eq!(attempt.dropped_phases(), vec![phase]);
        }
    }

    fn addresses() -> Vec<SocketAddr> {
        vec!["192.0.2.1:443".parse().unwrap(), "192.0.2.2:443".parse().unwrap()]
    }

    fn poll<F: Future>(future: Pin<&mut F>) -> Poll<F::Output> {
        future.poll(&mut Context::from_waker(Waker::noop()))
    }

    /// Extracts ready values from futures in deterministic tests.
    trait PollReadyExt<T> {
        /// Returns the ready value or fails the test when polling produced pending.
        fn unwrap_ready(self) -> T;
    }

    impl<T> PollReadyExt<T> for Poll<T> {
        fn unwrap_ready(self) -> T {
            match self {
                Self::Ready(value) => value,
                Self::Pending => panic!("expected scripted future to be ready"),
            }
        }
    }

    /// Returns scripted DNS results and records resolver requests for assertions.
    #[derive(Clone)]
    struct ScriptedResolver {
        /// Stores the one result that the next resolution request consumes.
        result: Arc<Mutex<Option<Result<Vec<SocketAddr>>>>>,
        /// Records hosts and ports passed to the resolver.
        calls: Arc<Mutex<Vec<(String, u16)>>>,
    }

    impl ScriptedResolver {
        fn success(addresses: Vec<SocketAddr>) -> Self {
            Self {
                result: Arc::new(Mutex::new(Some(Ok(addresses)))),
                calls: Arc::default(),
            }
        }

        fn calls(&self) -> Vec<(String, u16)> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl Resolver for ScriptedResolver {
        fn resolve(&self, host: String, port: u16) -> impl Future<Output = Result<Vec<SocketAddr>>> + Send + 'static {
            self.calls.lock().unwrap().push((host, port));
            let result = self.result.lock().unwrap().take();
            let result = result.unwrap();
            std::future::ready(result)
        }
    }

    /// Describes one result that a scripted connection helper returns next.
    enum AttemptScript {
        /// Returns a future that remains pending until the test drops it.
        Pending(ManualAttemptFuture),
        /// Completes with the provided stream value.
        Success(&'static str),
        /// Completes with an error in the selected connection phase.
        Failure(AttemptPhase, io::ErrorKind),
    }

    /// Delivers attempt scripts in launch order and records each address.
    #[derive(Clone)]
    struct ScriptedDialer {
        /// Holds the remaining results for future connection attempts.
        scripts: Arc<Mutex<VecDeque<AttemptScript>>>,
        /// Holds launched addresses for behavior assertions.
        launches: Arc<Mutex<Vec<SocketAddr>>>,
    }

    impl ScriptedDialer {
        fn new(scripts: Vec<AttemptScript>) -> Self {
            Self {
                scripts: Arc::new(Mutex::new(scripts.into())),
                launches: Arc::default(),
            }
        }

        fn launches(&self) -> Vec<SocketAddr> {
            self.launches.lock().unwrap().clone()
        }
    }

    impl Dialer for ScriptedDialer {
        type Stream = &'static str;
        type Future = ScriptedAttemptFuture;

        fn connect(&self, address: SocketAddr) -> Self::Future {
            self.launches.lock().unwrap().push(address);
            let script = self.scripts.lock().unwrap().pop_front();
            let script = script.unwrap();
            match script {
                AttemptScript::Pending(future) => ScriptedAttemptFuture::Pending(future),
                AttemptScript::Success(value) => ScriptedAttemptFuture::Ready(Some(Ok(value))),
                AttemptScript::Failure(phase, kind) => {
                    ScriptedAttemptFuture::Ready(Some(Err(AttemptFailure::from_io(address, phase, io::Error::from(kind)))))
                }
            }
        }
    }

    /// Adapts a manually controlled or immediately ready script into a future.
    enum ScriptedAttemptFuture {
        /// Delegates polling to a future that remains pending.
        Pending(ManualAttemptFuture),
        /// Supplies a one-shot result from an immediate script.
        Ready(Option<std::result::Result<&'static str, AttemptFailure>>),
    }

    impl Future for ScriptedAttemptFuture {
        type Output = std::result::Result<&'static str, AttemptFailure>;

        fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
            match &mut *self {
                Self::Pending(future) => Pin::new(future).poll(cx),
                Self::Ready(result) => Poll::Ready(result.take().unwrap()),
            }
        }
    }

    /// Creates pending attempts and observes when the connector cancels them.
    struct ManualAttempt {
        /// Records which connection phase the future represents.
        phase: AttemptPhase,
        /// Counts cancellation observations from the one future created by this handle.
        dropped: Arc<AtomicUsize>,
    }

    impl ManualAttempt {
        fn new(phase: AttemptPhase) -> Self {
            Self {
                phase,
                dropped: Arc::new(AtomicUsize::new(0)),
            }
        }

        fn future(&self) -> ManualAttemptFuture {
            ManualAttemptFuture {
                dropped: Arc::clone(&self.dropped),
            }
        }

        fn dropped(&self) -> usize {
            // A sequentially consistent load makes the test observe the drop
            // counter update even if the future was destroyed on another thread.
            self.dropped.load(Ordering::SeqCst)
        }

        fn dropped_phases(&self) -> Vec<AttemptPhase> {
            vec![self.phase.clone(); self.dropped()]
        }
    }

    /// Stays pending until dropped and records that cancellation for the test.
    struct ManualAttemptFuture {
        /// Receives a cancellation observation without locking during destruction.
        dropped: Arc<AtomicUsize>,
    }

    impl Future for ManualAttemptFuture {
        type Output = std::result::Result<&'static str, AttemptFailure>;

        fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Self::Output> {
            Poll::Pending
        }
    }

    impl Drop for ManualAttemptFuture {
        fn drop(&mut self) {
            // A sequentially consistent update makes destruction visible to the
            // matching test observation without locking the failure path.
            self.dropped.fetch_add(1, Ordering::SeqCst);
        }
    }
}
