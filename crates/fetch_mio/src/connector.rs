// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::future::poll_fn;
use std::io;
use std::iter::repeat_with;
use std::marker::PhantomData;
use std::mem::replace;
use std::net::{IpAddr, Ipv6Addr, SocketAddr, ToSocketAddrs};
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use arty::task::{JoinError, Scheduler};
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
    AttemptFailure, AttemptPhase, LABEL_DNS, LABEL_RUNTIME, LABEL_SCHEME_NOT_ALLOWED, NoSocketAddresses, SocketOptionFailure,
    UnsupportedScheme, connect_failures, io_error,
};
use crate::stream::registration_closed;

/// Sets the wait before another address attempt starts while an earlier one is pending.
///
/// Uses the recommended default Connection Attempt Delay from RFC 8305 Section 5
/// (see `docs/implementation.md`, "Staggered Happy Eyeballs loop and immediate
/// cancellation").
const HAPPY_EYEBALLS_DELAY: Duration = Duration::from_millis(250);

/// Bounds consecutive interrupted socket-check retries in debug builds.
///
/// This arbitrary cap gives mutation testing a deterministic progress assertion
/// without a clock. Release builds continue retrying interrupted checks.
#[cfg(debug_assertions)]
const MAX_INTERRUPT_RETRIES: u8 = 64;

/// A cloneable [`Service`] for [`BaseUri`] that opens nonblocking TCP
/// [`MioStream`] connections through `arty_mio`.
///
/// The connector accepts only `http` and `https` endpoint URIs and rejects other
/// schemes before DNS resolution or socket creation. It returns an unencrypted
/// TCP stream for either accepted scheme. Apply TLS in the layer above this
/// connector.
///
/// Numeric IPv4 and IPv6 endpoints connect directly to their exact address.
/// Host names resolve off Arty's asynchronous workers. The connector removes
/// duplicate results in first-seen order, interleaves IPv4 and IPv6 starting
/// with the first resolved family, and preserves order within each family. It
/// starts staggered parallel attempts across the resulting addresses, starts
/// the next address promptly after a failure or the stagger delay, and returns
/// the first successful stream it observes. It drops all remaining local dial
/// futures before returning; this does not specify when a remote peer observes
/// cancellation.
///
/// Construct and invoke the connector on its intended Arty worker. New
/// registrations prefer the calling worker's driver and fall back to the
/// retained `MioContext` attachment when no matching driver is active on the
/// calling thread. Cloning preserves the retained context without retargeting
/// the clone or moving existing registrations. The connector does not
/// implement `ThreadAware`.
///
/// The connector applies receive buffer, send buffer, and `TCP_NODELAY` settings
/// from [`MioConnectorOptions`]. Unset options use operating-system defaults.
///
/// [`Service`]: https://docs.rs/layered/latest/layered/trait.Service.html
/// [`BaseUri`]: https://docs.rs/templated_uri/latest/templated_uri/struct.BaseUri.html
#[derive(Clone, Debug)]
pub struct MioConnector {
    /// Registers each new TCP socket with an Arty worker driver.
    context: MioContext,
    /// Moves blocking hostname resolution off Arty's asynchronous workers.
    scheduler: Scheduler,
    /// Schedules Happy Eyeballs delays between connection attempts.
    clock: Clock,
    /// Supplies socket settings for every outbound TCP connection.
    options: MioConnectorOptions,
}

impl MioConnector {
    /// Creates a connector bound to a `MioContext`,
    /// [`Scheduler`](https://docs.rs/arty/latest/arty/task/struct.Scheduler.html),
    /// [`Clock`](https://docs.rs/tick/latest/tick/struct.Clock.html), and
    /// [`MioConnectorOptions`].
    ///
    /// The supplied `MioContext` must be associated with an active Mio driver
    /// on the intended Arty worker.
    ///
    /// # Examples
    ///
    /// ```
    /// use arty::task::Context;
    /// use arty_mio::{MioContext, MioOptions};
    /// use fetch_mio::{MioConnector, MioConnectorOptions};
    ///
    /// fn worker_connector(context: &Context) -> MioConnector {
    ///     MioConnector::new(
    ///         context.io().context::<MioContext>(&MioOptions::default()),
    ///         context.scheduler().clone(),
    ///         context.clock().clone(),
    ///         MioConnectorOptions::default(),
    ///     )
    /// }
    /// ```
    #[must_use]
    #[inline]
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

    /// Opens a raw TCP [`MioStream`] to the endpoint identified by `input`.
    ///
    /// The service accepts `http` and `https` URIs and returns an unencrypted TCP
    /// stream for both. It dials numeric IP literals directly. For host names, it
    /// resolves names off Arty's asynchronous workers and races multiple
    /// addresses with Happy Eyeballs.
    ///
    /// Before returning a successful stream, the service drops every remaining
    /// local dial future. Dropping the returned future stops waiting and
    /// prevents further dialing. It does not cancel an in-flight blocking name
    /// lookup or specify when a peer observes a closed socket.
    ///
    /// # Errors
    ///
    /// Returns a non-recoverable `scheme_not_allowed` error when `input` uses a
    /// scheme other than `http` or `https`.
    ///
    /// Returns a DNS error when hostname resolution fails or produces no socket
    /// addresses. Returns a runtime error when the blocking name-resolution
    /// task fails to join.
    ///
    /// If every address attempt fails, returns an aggregate connection error
    /// that covers socket connection, Mio registration, and socket-option
    /// failures. The last indexed failure in attempt order supplies the
    /// representative cause and controls error recovery classification.
    async fn execute(&self, input: BaseUri) -> Self::Out {
        validate_scheme(&input)?;
        // #[gamma::skip(try.propagate_to_unwrap, reason = "validate_scheme restricts the URI to http or https, both of which always have an effective port.")]
        let port = input.try_effective_port()?;
        let dialer = MioDialer {
            context: &self.context,
            options: self.options.socket,
        };
        // #[gamma::skip(call.replace_with_default, call_result.default, reason = "Defaulting the optional IP parse follows blocking DNS to the same numeric SocketAddr; this mutation preserves behavior but defeats the intended allocation-free fast path.")]
        if let Some(ip) = parse_ip_literal(input.host()) {
            return dial_single(&dialer, SocketAddr::new(ip, port)).await;
        }

        connect_with(
            &self.clock,
            input.host().to_owned(),
            port,
            &SystemResolver {
                scheduler: &self.scheduler,
            },
            &dialer,
        )
        .await
    }
}

/// Configuration for outbound connections made by [`MioConnector`].
///
/// The connector applies these settings through [`Self::socket`]. Every setting
/// starts unset, which leaves the corresponding operating-system TCP default in
/// effect.
///
/// # Examples
///
/// ```
/// use fetch_mio::MioConnectorOptions;
/// use fetch_options::SocketOptions;
///
/// let options = MioConnectorOptions::default().socket(SocketOptions::default().no_delay(true));
/// ```
#[derive(Clone, Debug, Default)]
#[non_exhaustive]
pub struct MioConnectorOptions {
    /// Receive buffer, send buffer, and `TCP_NODELAY` settings for every
    /// outbound connection.
    pub socket: SocketOptions,
}

impl MioConnectorOptions {
    /// Replaces the socket settings applied to every outbound TCP connection.
    ///
    /// # Examples
    ///
    /// ```
    /// use fetch_mio::MioConnectorOptions;
    /// use fetch_options::SocketOptions;
    ///
    /// let options = MioConnectorOptions::default().socket(SocketOptions::default().no_delay(true));
    /// ```
    #[must_use]
    #[inline]
    pub fn socket(mut self, socket: SocketOptions) -> Self {
        self.socket = socket;
        self
    }
}

/// Defines name resolution for the shared connection path.
///
/// This boundary lets production and scripted resolvers share `connect_with`
/// (see `docs/implementation.md`, "Worker-bound construction and testability").
trait Resolver {
    /// Resolves `(host, port)` into a non-empty address set.
    fn resolve(&self, host: String, port: u16) -> impl Future<Output = Result<ResolvedAddresses>> + Send + 'static;
}

/// Defines one-address dialing for the connection race.
///
/// Production and scripted connection components share the Happy Eyeballs state
/// machine through this boundary (see `docs/implementation.md`, "Worker-bound
/// construction and testability").
trait Dialer {
    /// Connected stream produced on success.
    type Stream;
    /// Unpinned single-attempt future stored in the attempt set.
    type Future: Future<Output = std::result::Result<Self::Stream, AttemptFailure>> + Send + Unpin;

    /// Starts one nonblocking connection attempt to `address`.
    fn connect(&self, address: SocketAddr) -> Self::Future;
}

/// Holds the non-empty ordered address set produced by a resolver.
///
/// The resolver boundary maintains this invariant so the connection race does
/// not need to re-check empty results (see `docs/implementation.md`, "Name
/// resolution, address ordering, and deterministic failure identity").
#[derive(Debug)]
struct ResolvedAddresses {
    /// Non-empty address list in connection-attempt order.
    addresses: Vec<SocketAddr>,
}

impl ResolvedAddresses {
    /// Creates an address set, rejecting an empty list with
    /// [`NoSocketAddresses`].
    fn try_new(addresses: Vec<SocketAddr>) -> io::Result<Self> {
        if addresses.is_empty() {
            return Err(io::Error::new(io::ErrorKind::AddrNotAvailable, NoSocketAddresses::new()));
        }

        Ok(Self { addresses })
    }
}

/// Parses numeric hosts without entering the blocking DNS path.
///
/// Accepts IPv6 with or without brackets, but does not accept bracketed IPv4
/// (see `docs/implementation.md`, "Name resolution, address ordering, and
/// deterministic failure identity").
fn parse_ip_literal(host: &str) -> Option<IpAddr> {
    if let Some(address) = host.strip_prefix('[').and_then(|rest| rest.strip_suffix(']')) {
        return address.parse::<Ipv6Addr>().ok().map(IpAddr::V6);
    }

    host.parse().ok()
}

/// Enforces the `http`-and-`https` scheme contract before resolution or dialing
/// (see `docs/design.md`, "Scheme validation and TLS boundary").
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

/// Resolves a hostname and passes its ordered addresses to the connection race
/// (see `docs/implementation.md`, "Worker-bound construction and testability").
async fn connect_with<R, D>(clock: &Clock, host: String, port: u16, resolver: &R, dialer: &D) -> Result<D::Stream>
where
    R: Resolver + Sync,
    D: Dialer + Sync,
    D::Stream: Send,
{
    let addresses = resolver.resolve(host, port).await?;
    race_connections(clock, addresses, dialer).await
}

/// Resolves names on Arty's blocking thread pool instead of its asynchronous
/// workers.
///
/// Dropping the returned future stops waiting and prevents later dialing. It
/// does not cancel a lookup already submitted to the blocking pool. See
/// `docs/implementation.md`, "Name resolution, address ordering, and
/// deterministic failure identity".
#[derive(Clone, Copy)]
struct SystemResolver<'a> {
    /// Borrowed scheduler cloned for each blocking resolution task.
    scheduler: &'a Scheduler,
}

impl Resolver for SystemResolver<'_> {
    fn resolve(&self, host: String, port: u16) -> impl Future<Output = Result<ResolvedAddresses>> + Send + 'static {
        let scheduler = self.scheduler.clone();
        async move {
            let join_result = scheduler
                .spawn_blocking(move || {
                    let addresses = (host.as_str(), port).to_socket_addrs()?;
                    prepare_socket_addresses(addresses)
                })
                .await;

            let result = join_result.map_err(blocking_join_error)?;
            result.map_err(|error| io_error(error, LABEL_DNS))
        }
    }
}

/// Collects resolver output and applies the non-empty address-set invariant.
fn collect_socket_addrs(addresses: impl Iterator<Item = SocketAddr>) -> io::Result<ResolvedAddresses> {
    ResolvedAddresses::try_new(addresses.collect())
}

/// Validates and orders raw resolver output within the blocking resolution task
/// (see `docs/implementation.md`, "Name resolution, address ordering, and
/// deterministic failure identity").
fn prepare_socket_addresses(addresses: impl Iterator<Item = SocketAddr>) -> io::Result<ResolvedAddresses> {
    let addresses = collect_socket_addrs(addresses)?;
    Ok(ResolvedAddresses {
        addresses: order_addresses(addresses.addresses),
    })
}

/// Maps a blocking-task join failure to a runtime `HttpError` with recovery
/// marked unavailable.
fn blocking_join_error(error: JoinError) -> HttpError {
    HttpError::other(error, RecoveryInfo::unavailable(), LABEL_RUNTIME)
}

/// Removes duplicate resolver results and interleaves IPv4 and IPv6 in attempt
/// order.
///
/// The first unique address selects the leading family. The function preserves
/// order within each family and returns zero- or one-element inputs without
/// extra allocation (see `docs/implementation.md`, "Name resolution, address
/// ordering, and deterministic failure identity").
fn order_addresses(mut addresses: Vec<SocketAddr>) -> Vec<SocketAddr> {
    if addresses.len() <= 1 {
        return addresses;
    }

    let mut unique = Vec::with_capacity(addresses.len());
    for &address in &addresses {
        if !unique.contains(&address) {
            unique.push(address);
        }
    }

    let prefer_ipv6 = unique.first().is_some_and(SocketAddr::is_ipv6);
    let mut ipv4 = unique.iter().copied().filter(SocketAddr::is_ipv4);
    let mut ipv6 = unique.iter().copied().filter(SocketAddr::is_ipv6);
    addresses.clear();

    while addresses.len() < unique.len() {
        let before = addresses.len();
        let first = if prefer_ipv6 { ipv6.next() } else { ipv4.next() };
        let second = if prefer_ipv6 { ipv4.next() } else { ipv6.next() };
        addresses.extend(first);
        addresses.extend(second);
        debug_assert!(
            addresses.len() > before,
            "the disjoint IPv4 and IPv6 iterators must contain an address while unique addresses remain unordered"
        );
    }

    addresses
}

/// Runs staggered Happy Eyeballs attempts over all resolved addresses.
///
/// The race delegates single-address inputs to `dial_single`, launches
/// addresses after failure or timer expiry, records failures by attempt order,
/// and drops losing attempts synchronously on success (see
/// `docs/implementation.md`, "Staggered Happy Eyeballs loop and immediate
/// cancellation").
async fn race_connections<D>(clock: &Clock, addresses: ResolvedAddresses, dialer: &D) -> Result<D::Stream>
where
    D: Dialer + Sync,
    D::Stream: Send,
{
    let addresses = addresses.addresses;

    if let [address] = addresses.as_slice() {
        return dial_single(dialer, *address).await;
    }

    // #[gamma::skip(expr.increment, reason = "Extra unused None slots are ignored by active-count tracking and flatten().")]
    let mut attempts = Attempts::new(addresses.len());
    let mut failures = repeat_with(|| None)
        // #[gamma::skip(expr.increment, reason = "Extra unused None slots are ignored by active-count tracking and flatten().")]
        .take(addresses.len())
        .collect::<Vec<Option<AttemptFailure>>>();
    let mut next = 0;

    launch(&mut attempts, next, addresses[next], dialer);
    next += 1;
    {
        let mut delay = clock.delay(HAPPY_EYEBALLS_DELAY);
        while next < addresses.len() {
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
                    Err(error) => failures[index] = Some(error),
                }
            }

            launch(&mut attempts, next, addresses[next], dialer);
            next += 1;
            // The completed delay needs replacement only when another address remains.
            // #[gamma::skip(cond.always_true, cond.always_false, cond.negate, reason = "The helper's remaining-address boundary is tested directly, and both launch triggers share this transition.")]
            if has_unlaunched_addresses(next, addresses.len()) {
                // #[gamma::skip(stmt.delete_assign, reason = "The controlled Delay has already completed, and its subsequent poll recreates the same launch boundary as replacing it.")]
                delay = clock.delay(HAPPY_EYEBALLS_DELAY);
            }
        }
    }

    while let Some((index, result)) = attempts.next().await {
        match result {
            Ok(stream) => return Ok(stream),
            Err(error) => failures[index] = Some(error),
        }
    }
    Err(finish_failures(failures))
}

/// Reports whether another resolved address has not started.
///
/// The connection race uses this check to avoid a trailing stagger timer after
/// the final launch.
const fn has_unlaunched_addresses(next: usize, address_count: usize) -> bool {
    next < address_count
}

/// Connects a single address without allocating race state.
///
/// This fast path preserves the aggregate `ConnectFailures` error shape for
/// numeric literals and single-address DNS results (see
/// `docs/implementation.md`, "Name resolution, address ordering, and
/// deterministic failure identity").
async fn dial_single<D>(dialer: &D, address: SocketAddr) -> Result<D::Stream>
where
    D: Dialer + Sync,
    D::Stream: Send,
{
    dialer.connect(address).await.map_err(finish_single_failure)
}

/// Wraps one failure with the same public error shape used by a failed race.
fn finish_single_failure(error: AttemptFailure) -> HttpError {
    connect_failures(vec![error])
}

/// Starts one dial attempt and stores it in its attempt-order slot.
fn launch<D>(attempts: &mut Attempts<D::Stream, D::Future>, index: usize, address: SocketAddr, dialer: &D)
where
    D: Dialer,
{
    // `race_connections` creates one slot per address and only passes values
    // from the bounded `next < addresses.len()` sequence.
    attempts.insert(index, dialer.connect(address));
}

/// Builds production connection attempts from borrowed worker state.
///
/// Borrowing shared state avoids cloning the connector context while each
/// attempt races (see `docs/implementation.md`, "Staggered Happy Eyeballs loop
/// and immediate cancellation").
struct MioDialer<'a> {
    /// Registers each attempted socket with the worker's Mio driver.
    context: &'a MioContext,
    /// Socket settings copied into each connection attempt.
    options: SocketOptions,
}

impl<'context> Dialer for MioDialer<'context> {
    type Stream = MioStream;
    type Future = MioConnectFuture<'context>;

    fn connect(&self, address: SocketAddr) -> Self::Future {
        MioConnectFuture {
            address,
            options: self.options,
            state: MioConnectState::Start(self.context),
        }
    }
}

/// Drives one Mio TCP connection from socket creation to ready stream.
///
/// The future stages buffer options before registration, completes the
/// nonblocking handshake, and applies `TCP_NODELAY` before producing a
/// `MioStream` (see `docs/implementation.md`, "Socket option staging and
/// nonblocking connect completion").
struct MioConnectFuture<'a> {
    /// Target address for this attempt.
    address: SocketAddr,
    /// Settings applied before registration and after connection completion.
    options: SocketOptions,
    /// Ensures the registered stream has one owner throughout the attempt.
    state: MioConnectState<'a>,
}

/// Tracks sole ownership of one Mio connection attempt.
///
/// These states prevent duplicate registration ownership and repeated polling
/// after completion (see `docs/implementation.md`, "Staggered Happy Eyeballs
/// loop and immediate cancellation").
enum MioConnectState<'a> {
    /// Initial state containing the context used to create and register a socket.
    Start(&'a MioContext),
    /// Registered nonblocking socket awaiting handshake completion.
    Connecting(Registered<TcpStream>),
    /// Terminal state entered after the future returns ready.
    Done,
}

impl Future for MioConnectFuture<'_> {
    type Output = std::result::Result<MioStream, AttemptFailure>;

    #[expect(clippy::panic, reason = "polling a completed private future violates its Future lifecycle")]
    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        let registration = match replace(&mut this.state, MioConnectState::Done) {
            MioConnectState::Start(context) => match start_connection(context, this.address, this.options) {
                Ok(registration) => registration,
                Err(error) => return Poll::Ready(Err(error)),
            },
            MioConnectState::Connecting(registration) => registration,
            MioConnectState::Done => panic!("MioConnectFuture was polled after it returned Ready"),
        };

        match poll_complete_connect(&registration, cx) {
            Poll::Ready(Ok(())) => {}
            Poll::Ready(Err(error)) => {
                return Poll::Ready(Err(AttemptFailure::from_io(this.address, AttemptPhase::Connect, error)));
            }
            Poll::Pending => {
                this.state = MioConnectState::Connecting(registration);
                return Poll::Pending;
            }
        }

        Poll::Ready(finish_connection(registration, this.address, this.options.no_delay))
    }
}

/// Creates, configures, and registers one nonblocking TCP connection.
///
/// Buffer options are staged before registration, which uses read and write
/// interest (see `docs/implementation.md`, "Socket option staging and
/// nonblocking connect completion").
#[cfg_attr(coverage_nightly, coverage(off))]
fn start_connection(
    context: &MioContext,
    address: SocketAddr,
    options: SocketOptions,
) -> std::result::Result<Registered<TcpStream>, AttemptFailure> {
    // #[gamma::skip(try.propagate_to_unwrap, reason = "The OS controls immediate TCP connect failures and provides no deterministic fault injection.")]
    let stream = TcpStream::connect(address).map_err(|error| AttemptFailure::from_io(address, AttemptPhase::Connect, error))?;
    // #[gamma::skip(try.propagate_to_unwrap, reason = "The OS controls socket-option rejection without deterministic fault injection.")]
    apply_buffer_options(&stream, options).map_err(|error| AttemptFailure::from_socket_option(address, error))?;
    context
        .register(stream, Interest::READABLE | Interest::WRITABLE)
        .map_err(|error| AttemptFailure::from_registration(address, error))
}

/// Applies `TCP_NODELAY` and transfers the registration into a `MioStream`
/// (see `docs/implementation.md`, "Socket option staging and nonblocking connect
/// completion").
fn finish_connection(
    registration: Registered<TcpStream>,
    address: SocketAddr,
    no_delay: Option<bool>,
) -> std::result::Result<MioStream, AttemptFailure> {
    if let Some(no_delay) = no_delay {
        registration
            .source()
            .map_err(registration_closed)
            .and_then(|source| source.set_nodelay(no_delay))
            .map_err(|error| AttemptFailure::from_socket_option(address, SocketOptionFailure::no_delay(no_delay, error)))?;
    }

    Ok(MioStream::new(registration))
}

/// Applies configured receive and send buffer sizes through `socket2::SockRef`.
fn apply_buffer_options(stream: &TcpStream, options: SocketOptions) -> std::result::Result<(), SocketOptionFailure> {
    let stream = SockRef::from(stream);
    apply_buffer_options_with(
        options,
        |size| {
            stream
                .set_recv_buffer_size(size)
                .map_err(|error| SocketOptionFailure::receive_buffer_size(size, error))
        },
        |size| {
            stream
                .set_send_buffer_size(size)
                .map_err(|error| SocketOptionFailure::send_buffer_size(size, error))
        },
    )
}

/// Applies configured buffer sizes through injected operations for deterministic
/// testing.
fn apply_buffer_options_with<E>(
    options: SocketOptions,
    set_recv: impl FnOnce(usize) -> std::result::Result<(), E>,
    set_send: impl FnOnce(usize) -> std::result::Result<(), E>,
) -> std::result::Result<(), E> {
    if let Some(size) = options.receive_buffer_size {
        set_recv(size as usize)?;
    }
    if let Some(size) = options.send_buffer_size {
        set_send(size as usize)?;
    }
    Ok(())
}

/// Waits for and verifies completion of a registered nonblocking TCP handshake.
fn poll_complete_connect(registration: &Registered<TcpStream>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
    poll_complete_connect_with(registration, context)
}

/// Supplies readiness and state inspection for connection completion.
///
/// The abstraction lets deterministic tests drive the retry loop without real
/// sockets (see `docs/implementation.md`, "Socket option staging and nonblocking
/// connect completion").
trait ConnectSocket {
    /// Polls the registration for write readiness.
    fn poll_write_ready(&self, context: &mut Context<'_>) -> Poll<io::Result<()>>;

    /// Inspects the socket state after write readiness.
    fn check_connect(&self) -> ConnectStep;
}

impl ConnectSocket for Registered<TcpStream> {
    fn poll_write_ready(&self, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Self::poll_write_ready(self, context).map(|result| result.map_err(registration_closed))
    }

    fn check_connect(&self) -> ConnectStep {
        let source = match self.source() {
            Ok(source) => source,
            Err(error) => return ConnectStep::Fail(registration_closed(error)),
        };
        evaluate_connect_step(source.take_error(), || source.peer_addr())
    }
}

/// Polls readiness and socket state until the handshake completes.
///
/// The loop retries interrupted checks immediately, waits for another readiness
/// notification while the handshake remains pending, and applies a debug-only
/// deterministic bound (see `docs/implementation.md`, "Socket option staging and
/// nonblocking connect completion").
fn poll_complete_connect_with(socket: &impl ConnectSocket, context: &mut Context<'_>) -> Poll<io::Result<()>> {
    #[cfg(debug_assertions)]
    let mut interrupts = 0_u8;

    'readiness: loop {
        match socket.poll_write_ready(context) {
            Poll::Ready(Ok(())) => {}
            Poll::Ready(Err(error)) => return Poll::Ready(Err(error)),
            Poll::Pending => return Poll::Pending,
        }

        loop {
            match socket.check_connect() {
                ConnectStep::Ready => return Poll::Ready(Ok(())),
                ConnectStep::Retry => {
                    // Progress check for mutation testing so a mutated check cannot spin forever.
                    #[cfg(debug_assertions)]
                    {
                        debug_assert!(
                            interrupts < MAX_INTERRUPT_RETRIES,
                            "connection check exceeded {MAX_INTERRUPT_RETRIES} consecutive interrupted retries"
                        );
                        interrupts = interrupts.saturating_add(1);
                    }
                }
                ConnectStep::Wait => {
                    #[cfg(debug_assertions)]
                    {
                        interrupts = 0;
                    }
                    continue 'readiness;
                }
                ConnectStep::Fail(error) => return Poll::Ready(Err(error)),
            }
        }
    }
}

#[derive(Debug)]
/// Selects the next action after inspecting a nonblocking TCP connection.
enum ConnectStep {
    /// Completes the handshake after the peer address becomes available.
    Ready,
    /// Repeats the socket-state check immediately after an interruption.
    Retry,
    /// Waits for another readiness notification.
    Wait,
    /// Completes the attempt with the supplied error.
    Fail(io::Error),
}

/// Classifies socket error and peer-address results into a connection step.
fn evaluate_connect_step(take_error: io::Result<Option<io::Error>>, peer_addr: impl FnOnce() -> io::Result<SocketAddr>) -> ConnectStep {
    match take_error {
        Ok(Some(error)) | Err(error) => return connect_step_from_error(error),
        Ok(None) => {}
    }

    match peer_addr() {
        Ok(_) => ConnectStep::Ready,
        Err(error) => connect_step_from_error(error),
    }
}

/// Classifies an error as an immediate retry, pending handshake, or failure.
fn connect_step_from_error(error: io::Error) -> ConnectStep {
    if error.kind() == io::ErrorKind::Interrupted {
        ConnectStep::Retry
    } else if is_connect_pending(&error) {
        ConnectStep::Wait
    } else {
        ConnectStep::Fail(error)
    }
}

/// Reports whether an I/O error represents an in-progress TCP handshake.
fn is_connect_pending(error: &io::Error) -> bool {
    matches!(error.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::NotConnected) || is_in_progress(error)
}

#[cfg(unix)]
/// Checks for the Unix in-progress connect error.
fn is_in_progress(error: &io::Error) -> bool {
    error.raw_os_error() == Some(libc::EINPROGRESS)
}

#[cfg(windows)]
/// Checks for the Windows in-progress connect error.
fn is_in_progress(error: &io::Error) -> bool {
    // Defined in Windows `WinError.h` under Windows Sockets Error Codes.
    const WSAEINPROGRESS: i32 = 10_036;
    error.raw_os_error() == Some(WSAEINPROGRESS)
}

#[cfg(not(any(unix, windows)))]
/// Reports no platform-specific in-progress error on unsupported platforms.
const fn is_in_progress(_error: &io::Error) -> bool {
    false
}

/// Compacts attempt-order failure slots into the public aggregate error.
fn finish_failures(failures: Vec<Option<AttemptFailure>>) -> HttpError {
    connect_failures(failures.into_iter().flatten().collect())
}

/// Owns in-flight dial futures in resolved attempt order.
///
/// The fixed-capacity slots let the connection race drop every losing future
/// when it returns (see `docs/implementation.md`, "Staggered Happy Eyeballs loop
/// and immediate cancellation").
struct Attempts<T, F> {
    /// In-flight futures indexed by resolved attempt order.
    slots: Vec<Option<F>>,
    /// Number of occupied slots that can still produce a result.
    active: usize,
    /// Binds stream output type `T` to the collection.
    _stream: PhantomData<fn() -> T>,
}

impl<T, F> Attempts<T, F>
where
    F: Future<Output = std::result::Result<T, AttemptFailure>> + Unpin,
{
    /// Allocates one bounded slot for every resolved address.
    fn new(capacity: usize) -> Self {
        Self {
            // #[gamma::skip(expr.increment, reason = "Extra unused None slots are ignored by active-count tracking and flatten().")]
            slots: repeat_with(|| None).take(capacity).collect(),
            active: 0,
            _stream: PhantomData,
        }
    }

    /// Inserts a newly launched future into a bounded attempt-order slot.
    fn insert(&mut self, index: usize, future: F) {
        // The caller supplies one launch index for each allocated slot. That
        // index never reaches the number of addresses because the race checks
        // `next < addresses.len()` before every launch.
        self.slots[index] = Some(future);
        self.active += 1;
    }

    /// Waits until one active attempt completes or all attempts finish.
    async fn next(&mut self) -> Option<(usize, std::result::Result<T, AttemptFailure>)> {
        poll_fn(|cx| self.poll_next(cx)).await
    }

    /// Polls occupied slots in attempt order and removes the next completed
    /// future.
    fn poll_next(&mut self, cx: &mut Context<'_>) -> Poll<Option<(usize, std::result::Result<T, AttemptFailure>)>> {
        if self.active == 0 {
            return Poll::Ready(None);
        }

        for (index, slot) in self.slots.iter_mut().enumerate() {
            let Some(future) = slot else {
                continue;
            };
            if let Poll::Ready(result) = Pin::new(future).poll(cx) {
                // #[gamma::skip(assign_value.default, reason = "Defaulting the Option slot also creates the required None value.")]
                *slot = None;
                self.active -= 1;
                return Poll::Ready(Some((index, result)));
            }
        }

        Poll::Pending
    }
}

#[cfg(any(test, feature = "benchmark"))]
#[doc(hidden)]
#[cfg_attr(
    not(feature = "benchmark"),
    allow(
        unreachable_pub,
        reason = "the normal feature build re-exports this module while unit tests compile it privately"
    )
)]
/// Provides a scripted connector benchmark harness with a controlled clock.
///
/// The harness measures address ordering and Happy Eyeballs scheduling without
/// operating-system DNS or socket I/O (see `docs/implementation.md`, "Scripted
/// connection benchmark").
pub mod benchmark {
    use std::any::type_name;
    use std::hint::black_box;
    use std::net::SocketAddr;
    use std::pin::{Pin, pin};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::task::{Context, Poll, Waker};
    use std::{fmt, io};

    use http_extensions::Result;
    use tick::{Clock, ClockControl};

    use crate::connector::{Dialer, HAPPY_EYEBALLS_DELAY, ResolvedAddresses, Resolver, connect_with, order_addresses};
    use crate::error::{AttemptFailure, AttemptPhase};

    /// Identifies a deterministic connector path exercised by the benchmark
    /// harness.
    #[derive(Clone, Copy, Debug)]
    pub enum Scenario {
        /// Connects one address, which succeeds immediately.
        OneAddress,
        /// Connects the first of two addresses, which succeeds immediately.
        TwoAddressesFirstSuccess,
        /// Keeps the first address pending until the Happy Eyeballs stagger delay
        /// launches the second address.
        DelayedSecondLaunch,
        /// Fails the first address immediately, then connects the second
        /// address.
        FastFailureThenSuccess,
        /// Fails both resolved addresses.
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

        pub(crate) fn addresses(self) -> Vec<SocketAddr> {
            let first = SocketAddr::from(([192, 0, 2, 1], 443));
            if matches!(self, Self::OneAddress) {
                vec![first]
            } else {
                // #[gamma::skip(collection.reverse_array, literal.int_decrement, literal.int_increment, literal.int_to_one, literal.int_to_zero, reason = "Documentation addresses and their port provide scenario labels; changing one numeric component remains behaviorally equivalent for the in-memory benchmark.")]
                let second = SocketAddr::from(([0x2001, 0xdb8, 0, 0, 0, 0, 0, 1], 443));
                vec![first, second]
            }
        }

        const fn needs_delay_advance(self) -> bool {
            matches!(self, Self::DelayedSecondLaunch)
        }

        #[cfg_attr(coverage_nightly, coverage(off))]
        const fn pending_diagnostic(self) -> &'static str {
            match self {
                Self::OneAddress | Self::TwoAddressesFirstSuccess => "attempt 0 is scripted to succeed immediately",
                Self::FastFailureThenSuccess => {
                    "attempt 0 is scripted to fail immediately, launching attempt 1, which is scripted to succeed immediately"
                }
                Self::AllFailures => {
                    "attempt 0 is scripted to fail immediately, launching attempt 1, which is scripted to fail immediately"
                }
                Self::DelayedSecondLaunch => "the 250 ms Happy Eyeballs delay launches attempt 1, which is scripted to succeed immediately",
            }
        }
    }

    /// Holds the prepared deterministic state for one benchmark iteration.
    pub struct Harness {
        /// Selects the connection path for this iteration.
        scenario: Scenario,
        /// Advances the controlled clock in delayed-launch scenarios.
        control: ClockControl,
        /// Supplies deterministic time to the connector.
        clock: Clock,
        /// Produces the scenario's addresses without network access.
        resolver: ScriptedResolver,
        /// Produces the scenario's scripted connection attempts.
        dialer: ScriptedDialer,
    }

    impl fmt::Debug for Harness {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.debug_struct(type_name::<Self>())
                .field("scenario", &self.scenario)
                .finish_non_exhaustive()
        }
    }

    impl Harness {
        /// Creates a fresh harness for `scenario`.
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

    /// Retains the result and launch count from a benchmark iteration.
    pub struct Output {
        /// Keeps the prepared state alive through result retention.
        harness: Harness,
        /// Stores the connector result.
        result: Result<usize>,
        /// Stores the number of attempts started.
        launches: usize,
    }

    impl fmt::Debug for Output {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.debug_struct(type_name::<Self>())
                .field("harness", &self.harness)
                .field("result", &self.result)
                .field("launches", &self.launches)
                .finish()
        }
    }

    impl Output {
        /// Returns the number of address attempts started during the run.
        #[must_use]
        pub const fn launches(&self) -> usize {
            self.launches
        }

        /// Reports whether the connector produced a stream.
        #[must_use]
        pub const fn succeeded(&self) -> bool {
            self.result.is_ok()
        }

        /// Passes the retained state and result through `black_box`.
        // #[gamma::skip(fn_value.unit, stmt.delete_call, reason = "Black-box retention intentionally has no observable behavior.")]
        pub fn retain(self) {
            black_box(self.harness);
            let _ = black_box(self.result);
        }
    }

    /// Runs one scripted connector benchmark iteration synchronously.
    ///
    /// # Panics
    ///
    /// Panics if a scenario remains pending after its configured clock
    /// advance.
    #[must_use]
    pub fn run(harness: Harness) -> Output {
        let scenario = harness.scenario;
        let result = {
            let future = connect_with(
                &harness.clock,
                // #[gamma::skip(literal.str_to_empty, literal.str_to_xyzzy, reason = "The scripted resolver never performs DNS, so the benchmark host is only diagnostic input.")]
                "benchmark.invalid".to_owned(),
                // #[gamma::skip(literal.int_decrement, literal.int_increment, literal.int_to_one, literal.int_to_zero, reason = "The scripted resolver never observes the port, so any port value selects the same benchmark path.")]
                443,
                &harness.resolver,
                &harness.dialer,
            );
            // Stack-pin to keep benchmark allocations limited to the connector.
            let mut future = pin!(future);
            poll_benchmark(scenario, &harness.control, future.as_mut())
        };

        // The counter only records same-thread observations after synchronous
        // polling. It does not publish associated state or synchronize tasks.
        let launches = harness.dialer.launches.load(Ordering::Relaxed);
        Output { harness, result, launches }
    }

    /// Polls a benchmark future to completion, advancing the controlled clock
    /// once when the scenario requires a stagger delay.
    pub(super) fn poll_benchmark<T>(scenario: Scenario, control: &ClockControl, mut future: Pin<&mut impl Future<Output = T>>) -> T {
        match poll(future.as_mut()) {
            Poll::Ready(output) => output,
            Poll::Pending if scenario.needs_delay_advance() => {
                control.advance(HAPPY_EYEBALLS_DELAY);
                expect_ready(scenario, poll(future.as_mut()))
            }
            Poll::Pending => unexpected_pending(scenario),
        }
    }

    /// Polls a scripted future with a no-op waker.
    fn poll<F: Future>(future: Pin<&mut F>) -> Poll<F::Output> {
        future.poll(&mut Context::from_waker(Waker::noop()))
    }

    #[cfg_attr(coverage_nightly, coverage(off))]
    /// Extracts a ready benchmark result or reports an unexpected pending state.
    fn expect_ready<T>(scenario: Scenario, poll: Poll<T>) -> T {
        match poll {
            Poll::Ready(value) => value,
            Poll::Pending => unexpected_pending(scenario),
        }
    }

    #[expect(clippy::panic, reason = "benchmark scripts fail fast when production behavior changes")]
    #[cfg_attr(coverage_nightly, coverage(off))]
    /// Panics with the scenario's reason for remaining pending.
    fn unexpected_pending(scenario: Scenario) -> ! {
        panic!(
            "scenario {scenario:?} remained pending even though {}",
            scenario.pending_diagnostic()
        )
    }

    /// Resolves benchmark host names from the selected scenario.
    struct ScriptedResolver {
        /// Selects the ordered addresses returned by the resolver.
        scenario: Scenario,
    }

    impl Resolver for ScriptedResolver {
        fn resolve(&self, _host: String, _port: u16) -> impl Future<Output = Result<ResolvedAddresses>> + Send + 'static {
            let scenario = self.scenario;
            async move {
                Ok(ResolvedAddresses {
                    addresses: order_addresses(scenario.addresses()),
                })
            }
        }
    }

    /// Describes the outcome of one deterministic benchmark attempt.
    #[derive(Clone, Copy, Debug)]
    enum AttemptScript {
        /// Keeps the attempt pending until the connector cancels it.
        Pending,
        /// Completes the attempt successfully.
        Success,
        /// Completes the attempt with a connection failure.
        Failure,
    }

    /// Starts benchmark attempts in scripted scenario order.
    struct ScriptedDialer {
        /// Defines the result of each attempt in launch order.
        scripts: &'static [AttemptScript],
        /// Counts launches for a same-thread benchmark observation after polling.
        ///
        /// Relaxed ordering is sufficient because this counter does not publish
        /// other state and is never used to synchronize the benchmark's polling.
        launches: AtomicUsize,
    }

    impl Dialer for ScriptedDialer {
        type Stream = usize;
        type Future = ScriptedAttempt;

        fn connect(&self, address: SocketAddr) -> Self::Future {
            let index = self.launches.fetch_add(1, Ordering::Relaxed);
            let script = *self
                .scripts
                .get(index)
                .unwrap_or_else(|| script_overflow(self.scripts.len(), index, address));
            ScriptedAttempt { address, index, script }
        }
    }

    #[cfg_attr(coverage_nightly, coverage(off))]
    // #[gamma::skip(parameter.default_shadow, reason = "The overflow helper is reachable only when benchmark scripts and scenario addresses disagree, in which case its panic is diagnostic.")]
    #[expect(
        clippy::panic,
        reason = "benchmark scripts fail fast when connector launches exceed the scenario definition"
    )]
    /// Panics when a connector launch exceeds the configured scripts.
    fn script_overflow(script_count: usize, index: usize, address: SocketAddr) -> ! {
        panic!("the scenario contains only {script_count} scripts and cannot launch attempt {index} for {address}")
    }

    /// Represents one scripted in-progress connection.
    struct ScriptedAttempt {
        /// Records the target address for failure diagnostics.
        address: SocketAddr,
        /// Identifies the stream returned on success.
        index: usize,
        /// Selects the result produced by this future.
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

    #[cfg(test)]
    #[cfg_attr(coverage_nightly, coverage(off))]
    mod tests {
        use std::panic::{RefUnwindSafe, UnwindSafe};

        use static_assertions::{assert_impl_all, assert_not_impl_any};

        use super::*;

        assert_impl_all!(Scenario: UnwindSafe, RefUnwindSafe);
        // The controlled clock exposes interior-mutability timer state, so an
        // unwind cannot promise that externally coordinated state is unchanged.
        assert_not_impl_any!(Harness: UnwindSafe, RefUnwindSafe);
        // Output retains the controlled clock and an opaque HttpError cause.
        assert_not_impl_any!(Output: UnwindSafe, RefUnwindSafe);

        #[test]
        #[should_panic(expected = "cannot launch attempt")]
        fn script_overflow_panics_with_attempt_details() {
            let dialer = ScriptedDialer {
                scripts: &[],
                launches: AtomicUsize::new(0),
            };

            _ = dialer.connect(SocketAddr::from(([192, 0, 2, 1], 443)));
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::error::Error as _;
    use std::future::{pending, ready};
    use std::iter::empty;
    #[cfg(debug_assertions)]
    use std::iter::once;
    use std::net::{TcpListener, TcpStream as StdTcpStream};
    use std::pin::pin;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::task::{Wake, Waker};

    use arty_io_core::{Driver as _, DriverOptions, DriverRole, IoContext};
    use arty_mio::MioOptions;
    use future_assert::FutureTestExt as _;
    use ohno::Labeled as _;
    use seatbelt::{Recovery as _, RecoveryKind};
    use thread_aware::{ThreadAware as _, ThreadBuilder};
    use tick::ClockControl;

    use super::*;
    use crate::error::{ConnectFailures, SocketOptionKind, SocketOptionValue};

    #[test]
    #[should_panic(expected = "remained pending")]
    fn benchmark_poll_rejects_unexpected_pending() {
        let control = ClockControl::new();

        benchmark::poll_benchmark(benchmark::Scenario::OneAddress, &control, pin!(pending::<()>()));
    }

    #[test]
    #[should_panic(expected = "remained pending")]
    fn benchmark_poll_does_not_advance_clock_for_immediate_scenario() {
        let control = ClockControl::new();
        let mut polls = 0;
        let future = poll_fn(move |_| {
            polls += 1;
            if polls == 1 { Poll::Pending } else { Poll::Ready(()) }
        });

        benchmark::poll_benchmark(benchmark::Scenario::OneAddress, &control, pin!(future));
    }

    #[test]
    fn parses_ip_literals_without_accepting_bracketed_ipv4() {
        assert_eq!(parse_ip_literal("127.0.0.1"), Some("127.0.0.1".parse().unwrap()));
        assert_eq!(parse_ip_literal("[::1]"), Some("::1".parse().unwrap()));
        assert_eq!(parse_ip_literal("::1"), Some("::1".parse().unwrap()));
        assert_eq!(parse_ip_literal("[127.0.0.1]"), None);
        assert_eq!(parse_ip_literal("example.com"), None);
    }

    #[test]
    fn address_order_interleaves_families_and_removes_duplicates() {
        let v4_a = "127.0.0.1:80".parse().unwrap();
        let v4_b = "127.0.0.2:80".parse().unwrap();
        let v4_c = "127.0.0.3:80".parse().unwrap();
        let v6_a = "[::1]:80".parse().unwrap();
        let v6_b = "[::2]:80".parse().unwrap();
        let v6_c = "[::3]:80".parse().unwrap();

        assert_eq!(order_addresses(vec![v6_a, v6_b, v4_a, v4_b, v6_a]), vec![v6_a, v4_a, v6_b, v4_b]);
        assert_eq!(order_addresses(vec![v4_a, v4_b, v6_a, v6_b, v4_a]), vec![v4_a, v6_a, v4_b, v6_b]);
        assert_eq!(order_addresses(vec![v4_a, v4_b, v4_c, v6_a]), vec![v4_a, v6_a, v4_b, v4_c]);
        assert_eq!(order_addresses(vec![v6_a, v6_b, v6_c, v4_a]), vec![v6_a, v4_a, v6_b, v6_c]);

        let mut empty = Vec::with_capacity(8);
        let empty_capacity = empty.capacity();
        empty = order_addresses(empty);
        assert!(empty.is_empty());
        assert_eq!(empty.capacity(), empty_capacity);

        let mut singleton = Vec::with_capacity(8);
        singleton.push(v4_a);
        let singleton_capacity = singleton.capacity();
        let singleton = order_addresses(singleton);
        assert_eq!(singleton, vec![v4_a]);
        assert_eq!(singleton.capacity(), singleton_capacity);
        assert_eq!(order_addresses(vec![v4_a, v4_a]), vec![v4_a]);
    }

    #[test]
    fn stagger_timer_requires_an_unlaunched_address() {
        assert!(!has_unlaunched_addresses(0, 0));
        assert!(!has_unlaunched_addresses(1, 1));
        assert!(has_unlaunched_addresses(1, 2));
    }

    #[test]
    fn connect_steps_classify_socket_checks() {
        #[cfg(unix)]
        let error = io::Error::from_raw_os_error(libc::EINPROGRESS);
        #[cfg(windows)]
        let error = io::Error::from_raw_os_error(10_036);
        #[cfg(not(any(unix, windows)))]
        let error = io::Error::from(io::ErrorKind::WouldBlock);

        assert!(matches!(
            evaluate_connect_step(Ok(Some(error)), || unreachable!()),
            ConnectStep::Wait
        ));
        assert!(matches!(
            evaluate_connect_step(Ok(Some(io::ErrorKind::WouldBlock.into())), || unreachable!()),
            ConnectStep::Wait
        ));
        assert!(matches!(
            evaluate_connect_step(Ok(Some(io::ErrorKind::Interrupted.into())), || unreachable!()),
            ConnectStep::Retry
        ));
        assert!(matches!(
            evaluate_connect_step(Ok(Some(io::ErrorKind::ConnectionRefused.into())), || unreachable!()),
            ConnectStep::Fail(_)
        ));
        assert!(matches!(
            evaluate_connect_step(Err(io::ErrorKind::ConnectionReset.into()), || unreachable!()),
            ConnectStep::Fail(_)
        ));
        assert!(matches!(
            evaluate_connect_step(Ok(None), || Ok("127.0.0.1:80".parse().unwrap())),
            ConnectStep::Ready
        ));
        assert!(matches!(
            evaluate_connect_step(Ok(None), || Err(io::ErrorKind::Interrupted.into())),
            ConnectStep::Retry
        ));
        assert!(matches!(
            evaluate_connect_step(Ok(None), || Err(io::ErrorKind::NotConnected.into())),
            ConnectStep::Wait
        ));
        assert!(matches!(
            evaluate_connect_step(Ok(None), || Err(io::ErrorKind::ConnectionRefused.into())),
            ConnectStep::Fail(_)
        ));
    }

    #[test]
    fn retry_rechecks_socket_without_polling_readiness_again() {
        let socket = ScriptedConnectSocket::new([Poll::Ready(Ok(()))], [ConnectStep::Retry, ConnectStep::Ready]);

        assert!(matches!(
            poll_complete_connect_with(&socket, &mut Context::from_waker(Waker::noop())),
            Poll::Ready(Ok(()))
        ));
        socket.assert_exhausted();
    }

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "consecutive interrupted retries")]
    fn retry_burst_has_deterministic_progress_bound() {
        let socket = ScriptedConnectSocket::new(
            [Poll::Ready(Ok(()))],
            repeat_with(|| ConnectStep::Retry).take(usize::from(MAX_INTERRUPT_RETRIES) + 1),
        );

        _ = poll_complete_connect_with(&socket, &mut Context::from_waker(Waker::noop()));
    }

    #[test]
    #[cfg(debug_assertions)]
    fn bounded_retry_burst_succeeds() {
        let socket = ScriptedConnectSocket::new(
            [Poll::Ready(Ok(()))],
            repeat_with(|| ConnectStep::Retry)
                .take(usize::from(MAX_INTERRUPT_RETRIES))
                .chain(once(ConnectStep::Ready)),
        );

        assert!(matches!(
            poll_complete_connect_with(&socket, &mut Context::from_waker(Waker::noop())),
            Poll::Ready(Ok(()))
        ));
        socket.assert_exhausted();
    }

    #[test]
    fn wait_polls_readiness_again_without_rechecking_socket() {
        let socket = ScriptedConnectSocket::new([Poll::Ready(Ok(())), Poll::Pending], [ConnectStep::Wait]);

        assert!(poll_complete_connect_with(&socket, &mut Context::from_waker(Waker::noop())).is_pending());
        socket.assert_exhausted();
    }

    #[test]
    fn terminal_connect_steps_complete_immediately() {
        let ready = ScriptedConnectSocket::new([Poll::Ready(Ok(()))], [ConnectStep::Ready]);
        assert!(matches!(
            poll_complete_connect_with(&ready, &mut Context::from_waker(Waker::noop())),
            Poll::Ready(Ok(()))
        ));
        ready.assert_exhausted();

        let failure = ScriptedConnectSocket::new(
            [Poll::Ready(Ok(()))],
            [ConnectStep::Fail(io::Error::from(io::ErrorKind::ConnectionRefused))],
        );
        let error = poll_complete_connect_with(&failure, &mut Context::from_waker(Waker::noop()))
            .unwrap_ready()
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::ConnectionRefused);
        failure.assert_exhausted();
    }

    #[test]
    fn connect_readiness_errors_and_pending_complete_without_socket_checks() {
        let failure = ScriptedConnectSocket::new([Poll::Ready(Err(io::Error::from(io::ErrorKind::BrokenPipe)))], []);
        let error = poll_complete_connect_with(&failure, &mut Context::from_waker(Waker::noop()))
            .unwrap_ready()
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
        failure.assert_exhausted();

        let pending = ScriptedConnectSocket::new([Poll::Pending], []);
        assert!(poll_complete_connect_with(&pending, &mut Context::from_waker(Waker::noop())).is_pending());
        pending.assert_exhausted();
    }

    #[test]
    fn socket_address_collection_rejects_empty_iterators_and_collects_values() {
        let address = "192.0.2.1:443".parse().unwrap();
        let error = collect_socket_addrs(empty()).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AddrNotAvailable);
        assert!(error.get_ref().unwrap().downcast_ref::<NoSocketAddresses>().is_some());
        assert_eq!(
            prepare_socket_addresses(empty()).unwrap_err().kind(),
            io::ErrorKind::AddrNotAvailable
        );
        assert_eq!(collect_socket_addrs([address].into_iter()).unwrap().addresses, vec![address]);
        assert_eq!(prepare_socket_addresses([address].into_iter()).unwrap().addresses, vec![address]);
    }

    #[test]
    fn resolver_success_reaches_the_dialer_without_dns() {
        let expected = "192.0.2.1:443".parse().unwrap();
        let resolver = ScriptedResolver::success(vec![expected]);
        let dialer = ScriptedDialer::new(vec![AttemptScript::Success("connected")]);

        let stream = connect_with(
            &ClockControl::new().to_clock(),
            "unused.invalid".to_owned(),
            443,
            &resolver,
            &dialer,
        )
        .unwrap_ready()
        .unwrap();

        assert_eq!(stream, "connected");
        assert_eq!(resolver.calls(), vec![("unused.invalid".to_owned(), 443)]);
        assert_eq!(dialer.launches(), vec![expected]);
    }

    #[test]
    fn resolver_errors_propagate_before_dialing() {
        let resolver = ScriptedResolver::failure(io_error(
            io::Error::new(io::ErrorKind::HostUnreachable, "scripted resolution failure"),
            LABEL_DNS,
        ));
        let dialer = ScriptedDialer::new(Vec::new());

        let error = connect_with(
            &ClockControl::new().to_clock(),
            "example.invalid".to_owned(),
            80,
            &resolver,
            &dialer,
        )
        .unwrap_ready()
        .unwrap_err();

        assert_eq!(error.label().as_str(), "dns");
        assert!(dialer.launches().is_empty());
        assert_eq!(resolver.calls(), vec![("example.invalid".to_owned(), 80)]);
    }

    #[arty::test]
    #[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
    async fn system_resolver_rejects_hosts_containing_nul(context: arty::task::Context) {
        let error = SystemResolver {
            scheduler: context.scheduler(),
        }
        .resolve("invalid\0host".to_owned(), 80)
        .await
        .unwrap_err();

        assert_eq!(error.label().as_str(), "dns");
        assert_eq!(error.recovery().kind(), RecoveryKind::Never);
    }

    #[test]
    fn system_resolver_reports_runtime_shutdown() {
        let runtime = arty::runtime::Runtime::new().unwrap();
        let scheduler = runtime.scheduler().block_on(async |context| context.scheduler().clone()).unwrap();
        runtime.stop().unwrap();

        let error = futures::executor::block_on(SystemResolver { scheduler: &scheduler }.resolve("127.0.0.1".to_owned(), 80)).unwrap_err();

        assert_eq!(error.label().as_str(), LABEL_RUNTIME.as_str());
        assert_eq!(error.recovery().kind(), RecoveryKind::Unavailable);
    }

    #[test]
    fn buffer_options_pass_exact_sizes_and_propagate_errors() {
        let options = SocketOptions::default().receive_buffer_size(8_192).send_buffer_size(16_384);
        let receive = RefCell::new(None);
        let send = RefCell::new(None);

        apply_buffer_options_with(
            options,
            |size| {
                receive.replace(Some(size));
                Ok::<(), io::Error>(())
            },
            |size| {
                send.replace(Some(size));
                Ok::<(), io::Error>(())
            },
        )
        .unwrap();

        assert_eq!(receive.into_inner(), Some(8_192));
        assert_eq!(send.into_inner(), Some(16_384));

        let receive_error = io::Error::new(io::ErrorKind::PermissionDenied, "receive option failed");
        let error = apply_buffer_options_with(
            options,
            |size| {
                assert_eq!(size, 8_192);
                Err(SocketOptionFailure::receive_buffer_size(size, receive_error))
            },
            |_| panic!("send option must not run after receive option failure"),
        )
        .unwrap_err();
        assert_eq!(error.kind(), SocketOptionKind::ReceiveBufferSize);
        assert_eq!(error.value(), SocketOptionValue::Bytes(8_192));
        assert_eq!(
            error.source().unwrap().downcast_ref::<io::Error>().unwrap().kind(),
            io::ErrorKind::PermissionDenied
        );

        let send_error = io::Error::new(io::ErrorKind::InvalidInput, "send option failed");
        let error = apply_buffer_options_with(
            options,
            |size| {
                assert_eq!(size, 8_192);
                Ok(())
            },
            |size| {
                assert_eq!(size, 16_384);
                Err(SocketOptionFailure::send_buffer_size(size, send_error))
            },
        )
        .unwrap_err();
        assert_eq!(error.kind(), SocketOptionKind::SendBufferSize);
        assert_eq!(error.value(), SocketOptionValue::Bytes(16_384));
        assert_eq!(
            error.source().unwrap().downcast_ref::<io::Error>().unwrap().kind(),
            io::ErrorKind::InvalidInput
        );
    }

    #[arty::test]
    #[cfg_attr(miri, ignore = "socket option queries use operating-system APIs")]
    async fn configured_socket_options_reach_the_registered_socket(context: arty::task::Context) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let options = SocketOptions::default()
            .no_delay(true)
            .receive_buffer_size(32_768)
            .send_buffer_size(65_536);
        let connector = MioConnector::new(
            context.io().context::<MioContext>(&MioOptions::default()),
            context.scheduler().clone(),
            context.clock().clone(),
            MioConnectorOptions::default().socket(options),
        );
        let stream = connector.execute(format!("http://{address}/").parse().unwrap()).await.unwrap();
        let baseline = StdTcpStream::connect(address).unwrap();
        let baseline_socket = SockRef::from(&baseline);
        baseline_socket.set_recv_buffer_size(32_768).unwrap();
        baseline_socket.set_send_buffer_size(65_536).unwrap();
        baseline.set_nodelay(true).unwrap();

        let configured_socket = SockRef::from(stream.tcp_stream());
        assert_eq!(
            configured_socket.recv_buffer_size().unwrap(),
            baseline_socket.recv_buffer_size().unwrap()
        );
        assert_eq!(
            configured_socket.send_buffer_size().unwrap(),
            baseline_socket.send_buffer_size().unwrap()
        );
        assert_eq!(stream.tcp_stream().nodelay().unwrap(), baseline.nodelay().unwrap());
    }

    #[arty::test]
    #[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
    async fn detached_context_completes_with_registration_failure(context: arty::task::Context) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let io = MioContext::new(MioOptions::default());
        let mut future = Box::pin(MioConnectFuture {
            address,
            options: SocketOptions::default(),
            state: MioConnectState::Start(&io),
        });

        let error = future.as_mut().await.unwrap_err();
        assert_eq!(error.phase(), &AttemptPhase::Registration);
        drop((listener, context));
    }

    #[test]
    #[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
    fn finishing_connection_reports_closed_registration() {
        let (context, driver) = manual_driver();
        let (source, _peer) = connected_mio_stream();
        let registration = context.register(source, Interest::WRITABLE).unwrap();
        driver.shutdown().unwrap();

        let error = finish_connection(registration, "192.0.2.1:443".parse().unwrap(), Some(true)).unwrap_err();

        assert_eq!(error.phase(), &AttemptPhase::SocketOption);
        let cause = error.source().unwrap().downcast_ref::<SocketOptionFailure>().unwrap();
        assert_eq!(cause.kind(), SocketOptionKind::NoDelay);
        assert_eq!(cause.value(), SocketOptionValue::Enabled(true));
        assert_eq!(
            cause.source().unwrap().downcast_ref::<io::Error>().unwrap().kind(),
            io::ErrorKind::BrokenPipe
        );
    }

    #[test]
    #[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
    fn source_error_after_readiness_reports_closed_registration() {
        let (context, driver) = manual_driver();
        let (source, _peer) = connected_mio_stream();
        let registration = context.register(source, Interest::WRITABLE).unwrap();
        driver.shutdown().unwrap();

        let step = ConnectSocket::check_connect(&registration);
        assert!(matches!(step, ConnectStep::Fail(ref error) if error.kind() == io::ErrorKind::BrokenPipe));
        let socket = ScriptedConnectSocket::new([Poll::Ready(Ok(()))], [step]);
        let error = poll_complete_connect_with(&socket, &mut Context::from_waker(Waker::noop()))
            .unwrap_ready()
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
        assert!(error.get_ref().unwrap().downcast_ref::<arty_mio::RegistrationClosed>().is_some());
        socket.assert_exhausted();
    }

    #[test]
    fn benchmark_scenarios_cover_harness_outputs() {
        let scenarios = [
            benchmark::Scenario::OneAddress,
            benchmark::Scenario::TwoAddressesFirstSuccess,
            benchmark::Scenario::DelayedSecondLaunch,
            benchmark::Scenario::FastFailureThenSuccess,
            benchmark::Scenario::AllFailures,
        ];

        for scenario in scenarios {
            let output = benchmark::run(benchmark::Harness::new(scenario));
            assert_eq!(output.succeeded(), !matches!(scenario, benchmark::Scenario::AllFailures));
            assert!(output.launches() > 0);
            assert!(!format!("{output:?}").is_empty());
            output.retain();
        }

        assert_eq!(benchmark::Scenario::OneAddress.addresses().len(), 1);
        assert_eq!(benchmark::Scenario::TwoAddressesFirstSuccess.addresses().len(), 2);
    }

    #[test]
    fn empty_resolution_reports_dns_failure() {
        let error = ResolvedAddresses::try_new(Vec::new()).unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::AddrNotAvailable);
        assert!(error.get_ref().unwrap().downcast_ref::<NoSocketAddresses>().is_some());
    }

    #[test]
    fn immediate_success_returns_before_all_addresses_are_launched() {
        let dialer = ScriptedDialer::new(vec![AttemptScript::Success("first")]);
        let expected = three_addresses();

        assert_eq!(
            race_connections(&ClockControl::new().to_clock(), resolved(expected.clone()), &dialer)
                .unwrap_ready()
                .unwrap(),
            "first"
        );
        assert_eq!(dialer.launches(), expected[..1]);
    }

    #[test]
    fn happy_eyeballs_launches_second_address_after_250_ms() {
        let first = ManualAttempt::new();
        let dialer = ScriptedDialer::new(vec![AttemptScript::Pending(first.future()), AttemptScript::Success("second")]);
        let control = ClockControl::new();
        let clock = control.to_clock();
        let addresses = addresses();
        let mut future = pin!(race_connections(&clock, resolved(addresses.clone()), &dialer));

        assert!(poll(future.as_mut()).is_pending());
        assert_eq!(dialer.launches(), vec![addresses[0]]);

        control.advance(Duration::from_millis(249));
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

        assert_eq!(
            race_connections(&clock, resolved(addresses()), &dialer).unwrap_ready().unwrap(),
            "second"
        );
        assert_eq!(dialer.launches().len(), 2);
    }

    #[test]
    fn fast_failure_restarts_delay_before_third_launch() {
        let first = ManualAttempt::new();
        let dialer = ScriptedDialer::new(vec![
            AttemptScript::FailureAfterPolls(1, AttemptPhase::Connect, io::ErrorKind::ConnectionRefused),
            AttemptScript::Pending(first.future()),
            AttemptScript::Success("third"),
        ]);
        let control = ClockControl::new();
        let clock = control.to_clock();
        let addresses = three_addresses();
        let mut future = pin!(race_connections(&clock, resolved(addresses.clone()), &dialer));

        assert!(poll(future.as_mut()).is_pending());
        assert_eq!(dialer.launches(), addresses[..1]);
        control.advance(Duration::from_millis(100));
        assert!(poll(future.as_mut()).is_pending());
        assert_eq!(dialer.launches(), addresses[..2]);
        control.advance(Duration::from_millis(249));
        assert!(poll(future.as_mut()).is_pending());
        assert_eq!(dialer.launches(), addresses[..2]);
        control.advance(Duration::from_millis(1));

        assert_eq!(poll(future.as_mut()).unwrap_ready().unwrap(), "third");
        assert_eq!(dialer.launches(), addresses);
    }

    #[test]
    fn pending_attempts_launch_on_successive_delays() {
        let first = ManualAttempt::new();
        let second = ManualAttempt::new();
        let dialer = ScriptedDialer::new(vec![
            AttemptScript::Pending(first.future()),
            AttemptScript::Pending(second.future()),
            AttemptScript::Success("third"),
        ]);
        let control = ClockControl::new();
        let clock = control.to_clock();
        let addresses = three_addresses();
        let mut future = pin!(race_connections(&clock, resolved(addresses.clone()), &dialer));

        assert!(poll(future.as_mut()).is_pending());
        control.advance(Duration::from_millis(249));
        assert!(poll(future.as_mut()).is_pending());
        assert_eq!(dialer.launches(), addresses[..1]);
        control.advance(Duration::from_millis(1));
        assert!(poll(future.as_mut()).is_pending());
        assert_eq!(dialer.launches(), addresses[..2]);
        control.advance(Duration::from_millis(249));
        assert!(poll(future.as_mut()).is_pending());
        assert_eq!(dialer.launches(), addresses[..2]);
        control.advance(Duration::from_millis(1));

        assert_eq!(poll(future.as_mut()).unwrap_ready().unwrap(), "third");
        assert_eq!(dialer.launches(), addresses);
    }

    #[test]
    fn final_delayed_launch_leaves_no_trailing_timer() {
        let first = ManualAttempt::new();
        let second = ManualAttempt::new();
        let dialer = ScriptedDialer::new(vec![
            AttemptScript::Pending(first.future()),
            AttemptScript::Pending(second.future()),
        ]);
        let control = ClockControl::new();
        let clock = control.to_clock();
        let wake_counter = Arc::new(WakeCounter::default());
        let waker = Waker::from(Arc::clone(&wake_counter));
        let mut future = pin!(race_connections(&clock, resolved(addresses()), &dialer));

        assert!(poll_with(future.as_mut(), &waker).is_pending());
        control.advance(HAPPY_EYEBALLS_DELAY);
        assert!(poll_with(future.as_mut(), &waker).is_pending());
        let wakes_after_final_launch = wake_counter.count();

        control.advance(HAPPY_EYEBALLS_DELAY);
        assert_eq!(
            wake_counter.count(),
            wakes_after_final_launch,
            "the final launch must not arm another delay"
        );
    }

    #[test]
    fn final_failure_launch_drops_armed_stagger_timer() {
        let second = ManualAttempt::new();
        let dialer = ScriptedDialer::new(vec![
            AttemptScript::FailureAfterPolls(1, AttemptPhase::Connect, io::ErrorKind::ConnectionRefused),
            AttemptScript::Pending(second.future()),
        ]);
        let control = ClockControl::new();
        let clock = control.to_clock();
        let wake_counter = Arc::new(WakeCounter::default());
        let waker = Waker::from(Arc::clone(&wake_counter));
        let mut future = pin!(race_connections(&clock, resolved(addresses()), &dialer));

        assert!(poll_with(future.as_mut(), &waker).is_pending());

        assert!(poll_with(future.as_mut(), &waker).is_pending());
        assert_eq!(dialer.launches(), addresses());
        let wakes_after_final_launch = wake_counter.count();

        control.advance(HAPPY_EYEBALLS_DELAY);
        assert_eq!(
            wake_counter.count(),
            wakes_after_final_launch,
            "the final launch must unregister the armed stagger delay"
        );
    }

    #[test]
    fn all_address_failures_select_last_indexed_result_after_reversed_completion() {
        let dialer = ScriptedDialer::new(vec![
            AttemptScript::FailureAfterPolls(3, AttemptPhase::Registration, io::ErrorKind::BrokenPipe),
            AttemptScript::Failure(AttemptPhase::Connect, io::ErrorKind::NetworkUnreachable),
        ]);
        let control = ClockControl::new();
        let clock = control.to_clock();
        let mut future = pin!(race_connections(&clock, resolved(addresses()), &dialer));

        assert!(poll(future.as_mut()).is_pending());
        control.advance(HAPPY_EYEBALLS_DELAY);
        let error = poll(future.as_mut()).unwrap_ready().unwrap_err();

        assert_eq!(error.label().as_str(), "connect");
        assert_eq!(error.recovery().kind(), RecoveryKind::Unavailable);
        let aggregate = error.source().unwrap().downcast_ref::<ConnectFailures>().unwrap();
        let representative = aggregate.source().unwrap().downcast_ref::<AttemptFailure>().unwrap();
        assert_eq!(representative.phase(), &AttemptPhase::Connect);
        assert_eq!(
            representative.source().unwrap().downcast_ref::<io::Error>().unwrap().kind(),
            io::ErrorKind::NetworkUnreachable
        );
    }

    #[test]
    fn single_address_failure_preserves_attempt_error_and_public_wrapper() {
        let address = addresses()[0];
        let dialer = ScriptedDialer::new(vec![AttemptScript::Failure(AttemptPhase::Registration, io::ErrorKind::BrokenPipe)]);

        let error = race_connections(&ClockControl::new().to_clock(), resolved(vec![address]), &dialer)
            .unwrap_ready()
            .unwrap_err();

        assert_eq!(error.label().as_str(), "connect.registration");
        assert_eq!(error.recovery().kind(), RecoveryKind::Retry);
        let failure = error.source().unwrap().source().unwrap().downcast_ref::<AttemptFailure>().unwrap();
        assert_eq!(failure.phase(), &AttemptPhase::Registration);
        assert_eq!(
            failure.source().unwrap().downcast_ref::<io::Error>().unwrap().kind(),
            io::ErrorKind::BrokenPipe
        );
    }

    #[test]
    fn dropping_a_pending_connection_attempt_cleans_it_up() {
        let attempt = ManualAttempt::new();
        let dialer = ScriptedDialer::new(vec![AttemptScript::Pending(attempt.future())]);
        let clock = ClockControl::new().to_clock();
        let mut future = Box::pin(race_connections(&clock, resolved(vec![addresses()[0]]), &dialer));

        assert!(poll(future.as_mut()).is_pending());
        drop(future);
        assert_eq!(attempt.dropped(), 1);
    }

    fn addresses() -> Vec<SocketAddr> {
        vec!["192.0.2.1:443".parse().unwrap(), "192.0.2.2:443".parse().unwrap()]
    }

    fn resolved(addresses: Vec<SocketAddr>) -> ResolvedAddresses {
        ResolvedAddresses::try_new(addresses).unwrap()
    }

    fn three_addresses() -> Vec<SocketAddr> {
        vec![
            "192.0.2.1:443".parse().unwrap(),
            "192.0.2.2:443".parse().unwrap(),
            "192.0.2.3:443".parse().unwrap(),
        ]
    }

    fn connected_mio_stream() -> (TcpStream, StdTcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let peer = StdTcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (stream, _) = listener.accept().unwrap();
        stream.set_nonblocking(true).unwrap();
        (TcpStream::from_std(stream), peer)
    }

    fn manual_driver() -> (MioContext, <MioContext as IoContext>::Driver) {
        let mut context = MioContext::new(MioOptions::default());
        let worker = ThreadBuilder::default().build(std::thread::current().id());
        context.relocate(None, &worker);
        let driver = context
            .driver(DriverOptions::new(worker, Waker::noop().clone(), DriverRole::Primary))
            .unwrap();
        (context, driver)
    }

    fn poll<F: Future>(future: Pin<&mut F>) -> Poll<F::Output> {
        poll_with(future, Waker::noop())
    }

    fn poll_with<F: Future>(future: Pin<&mut F>, waker: &Waker) -> Poll<F::Output> {
        future.poll(&mut Context::from_waker(waker))
    }

    /// Records wakes in single-threaded connection-loop tests.
    #[derive(Default)]
    struct WakeCounter(AtomicUsize);

    impl WakeCounter {
        fn count(&self) -> usize {
            self.0.load(Ordering::Relaxed)
        }
    }

    impl Wake for WakeCounter {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }

        fn wake_by_ref(self: &Arc<Self>) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Extends scripted polls with deterministic ready-value extraction.
    trait PollReadyExt<T> {
        /// Extracts a ready value and fails the test on `Pending`.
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

    /// Scripts readiness and socket-state results for connection-loop tests.
    struct ScriptedConnectSocket {
        /// Readiness results consumed in polling order.
        readiness: RefCell<VecDeque<Poll<io::Result<()>>>>,
        /// Socket-state results consumed after successful readiness.
        steps: RefCell<VecDeque<ConnectStep>>,
    }

    impl ScriptedConnectSocket {
        fn new(readiness: impl IntoIterator<Item = Poll<io::Result<()>>>, steps: impl IntoIterator<Item = ConnectStep>) -> Self {
            Self {
                readiness: RefCell::new(readiness.into_iter().collect()),
                steps: RefCell::new(steps.into_iter().collect()),
            }
        }

        fn assert_exhausted(&self) {
            assert!(self.readiness.borrow().is_empty());
            assert!(self.steps.borrow().is_empty());
        }
    }

    impl ConnectSocket for ScriptedConnectSocket {
        fn poll_write_ready(&self, _context: &mut Context<'_>) -> Poll<io::Result<()>> {
            self.readiness.borrow_mut().pop_front().unwrap()
        }

        fn check_connect(&self) -> ConnectStep {
            self.steps.borrow_mut().pop_front().unwrap()
        }
    }

    /// Produces scripted DNS results while recording resolver requests.
    #[derive(Clone)]
    struct ScriptedResolver {
        /// One-shot result consumed by the next request.
        result: Arc<Mutex<Option<Result<ResolvedAddresses>>>>,
        /// Hosts and ports supplied to the resolver.
        calls: Arc<Mutex<Vec<(String, u16)>>>,
    }

    impl ScriptedResolver {
        fn success(addresses: Vec<SocketAddr>) -> Self {
            Self {
                result: Arc::new(Mutex::new(Some(
                    ResolvedAddresses::try_new(addresses).map_err(|error| io_error(error, LABEL_DNS)),
                ))),
                calls: Arc::default(),
            }
        }

        fn failure(error: HttpError) -> Self {
            Self {
                result: Arc::new(Mutex::new(Some(Err(error)))),
                calls: Arc::default(),
            }
        }

        fn calls(&self) -> Vec<(String, u16)> {
            self.calls
                .lock()
                .unwrap_or_else(|_| panic!("resolver call log lock was poisoned"))
                .clone()
        }
    }

    impl Resolver for ScriptedResolver {
        fn resolve(&self, host: String, port: u16) -> impl Future<Output = Result<ResolvedAddresses>> + Send + 'static {
            self.calls
                .lock()
                .unwrap_or_else(|_| panic!("resolver call log lock was poisoned"))
                .push((host, port));
            let result = self
                .result
                .lock()
                .unwrap_or_else(|_| panic!("resolver result lock was poisoned"))
                .take();
            let result = result.unwrap();
            ready(result)
        }
    }

    /// Selects the result produced by the next scripted connection attempt.
    enum AttemptScript {
        /// Produces a future that remains pending until dropped.
        Pending(ManualAttemptFuture),
        /// Produces the supplied stream value.
        Success(&'static str),
        /// Produces an error in the selected connection phase.
        Failure(AttemptPhase, io::ErrorKind),
        /// Produces an error after the selected number of pending polls.
        FailureAfterPolls(usize, AttemptPhase, io::ErrorKind),
    }

    /// Delivers connection scripts and records each launched address.
    #[derive(Clone)]
    struct ScriptedDialer {
        /// Remaining scripts in launch order.
        scripts: Arc<Mutex<VecDeque<AttemptScript>>>,
        /// Launched addresses used by assertions.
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
            self.launches
                .lock()
                .unwrap_or_else(|_| panic!("dialer launch log lock was poisoned"))
                .clone()
        }
    }

    impl Dialer for ScriptedDialer {
        type Stream = &'static str;
        type Future = ScriptedAttemptFuture;

        fn connect(&self, address: SocketAddr) -> Self::Future {
            self.launches
                .lock()
                .unwrap_or_else(|_| panic!("dialer launch log lock was poisoned"))
                .push(address);
            let script = self
                .scripts
                .lock()
                .unwrap_or_else(|_| panic!("dialer script queue lock was poisoned"))
                .pop_front();
            let script = script.unwrap();
            match script {
                AttemptScript::Pending(future) => ScriptedAttemptFuture::Pending(future),
                AttemptScript::Success(value) => ScriptedAttemptFuture::Ready(Some(Ok(value))),
                AttemptScript::Failure(phase, kind) => {
                    ScriptedAttemptFuture::Ready(Some(Err(AttemptFailure::from_io(address, phase, io::Error::from(kind)))))
                }
                AttemptScript::FailureAfterPolls(pending_polls, phase, kind) => ScriptedAttemptFuture::FailureAfterPolls {
                    pending_polls,
                    failure: Some(Err(AttemptFailure::from_io(address, phase, io::Error::from(kind)))),
                },
            }
        }
    }

    /// Converts a scripted connection outcome into a future.
    enum ScriptedAttemptFuture {
        /// Delegates to a manually controlled pending future.
        Pending(ManualAttemptFuture),
        /// Holds an immediate one-shot result.
        Ready(Option<std::result::Result<&'static str, AttemptFailure>>),
        /// Delays one scripted failure for a fixed number of polls.
        FailureAfterPolls {
            /// Remaining polls before the failure becomes ready.
            pending_polls: usize,
            /// One-shot failure produced after pending polls finish.
            failure: Option<std::result::Result<&'static str, AttemptFailure>>,
        },
    }

    impl Future for ScriptedAttemptFuture {
        type Output = std::result::Result<&'static str, AttemptFailure>;

        fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
            match &mut *self {
                Self::Pending(future) => Pin::new(future).poll(cx),
                Self::Ready(result) => Poll::Ready(result.take().unwrap()),
                Self::FailureAfterPolls { pending_polls, failure } => {
                    if *pending_polls > 0 {
                        *pending_polls -= 1;
                        Poll::Pending
                    } else {
                        Poll::Ready(failure.take().unwrap())
                    }
                }
            }
        }
    }

    /// Creates a pending attempt and observes its destruction.
    struct ManualAttempt {
        /// Shared count of destruction observations for this handle's future.
        dropped: Arc<AtomicUsize>,
    }

    impl ManualAttempt {
        fn new() -> Self {
            Self {
                dropped: Arc::new(AtomicUsize::new(0)),
            }
        }

        fn future(&self) -> ManualAttemptFuture {
            ManualAttemptFuture {
                dropped: Arc::clone(&self.dropped),
            }
        }

        fn dropped(&self) -> usize {
            // The test observes after synchronous polling or an explicit drop.
            // That sequencing establishes destruction before this same-thread
            // relaxed load; the counter is not a cross-thread completion signal.
            self.dropped.load(Ordering::Relaxed)
        }
    }

    /// Remains pending and records its destruction for connection-race tests.
    struct ManualAttemptFuture {
        /// Shared destruction counter updated without locking.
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
            // The test's poll/drop sequencing controls when this count is
            // observed. The atomic records a count and publishes no other state.
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }
}
