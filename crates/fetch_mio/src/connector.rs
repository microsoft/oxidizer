// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::any::type_name;
use std::future::poll_fn;
use std::marker::PhantomData;
use std::mem::replace;
use std::net::{IpAddr, Ipv6Addr, SocketAddr, ToSocketAddrs};
use std::pin::Pin;
use std::result::Result as StdResult;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};
use std::{fmt, io};

use arty::io::ContextHandle;
use arty::task::{JoinError, Scheduler};
use arty_mio::{MioContext, Registered, RegistrationClosed};
use http::uri::Scheme;
use http_extensions::{HttpError, Result};
use layered::Service;
use mio::Interest;
use mio::net::TcpStream;
use recoverable::RecoveryInfo;
use socket2::SockRef;
use templated_uri::BaseUri;
use thread_aware::ThreadAware;
use tick::{Clock, Delay};

use self::resolved_addresses::ResolvedAddresses;
use crate::MioStream;
use crate::error::{
    AttemptFailure, LABEL_DNS, LABEL_RUNTIME, LABEL_SCHEME_NOT_ALLOWED, SocketOptionFailure, UnsupportedScheme, connect_failures,
    dns_lookup_failure, io_error,
};

/// Sets the RFC 8305 Connection Attempt Delay.
///
/// Ref: `docs/implementation.md`, "Staggered Happy Eyeballs loop and immediate cancellation".
const CONNECTION_ATTEMPT_DELAY: Duration = Duration::from_millis(250);

/// Sets the RFC 8305 section 5 floor between connection-attempt starts.
///
/// Ref: RFC 8305, section 5, "Connection Attempts".
const MIN_CONNECTION_ATTEMPT_DELAY: Duration = Duration::from_millis(10);

/// Caps interrupted socket checks in unit and mutation tests.
///
/// This generous arbitrary bound sits well above legitimate interruption
/// bursts in tests but remains small enough to expose progress-breaking
/// mutations without a long hang.
#[cfg(test)]
const MAX_INTERRUPT_RETRIES: u8 = 64;

/// Opens raw nonblocking TCP connections for a [`Service`] request.
///
/// The connector accepts only `http` and `https` URIs and rejects other schemes
/// before name resolution or socket creation as non-recoverable failures. It
/// connects to DNS names and IP addresses and returns a raw, unencrypted
/// [`MioStream`] for either scheme. Higher layers own TLS.
///
/// Every outbound connection enables `TCP_NODELAY`. [`MioConnectorOptions`]
/// supplies optional receive and send buffer sizes. Unset buffer sizes keep the
/// operating-system defaults.
///
/// The connector supports `ThreadAware` relocation to another worker in the
/// same Arty runtime.
///
/// [`Service`]: https://docs.rs/layered/latest/layered/trait.Service.html
/// [`BaseUri`]: https://docs.rs/templated_uri/latest/templated_uri/struct.BaseUri.html
#[derive(Clone, ThreadAware)]
pub struct MioConnector {
    /// Retains the worker driver used for new TCP registrations.
    context: ContextHandle<MioContext>,
    /// Runs host-name resolution outside asynchronous workers.
    scheduler: Scheduler,
    /// Schedules delays between connection attempts.
    clock: Clock,
    /// Supplies buffer sizes for outbound sockets.
    // Options are plain configuration and have no thread affinity.
    #[thread_aware(skip)]
    options: MioConnectorOptions,
}

impl fmt::Debug for MioConnector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct(type_name::<Self>())
            .field("options", &self.options)
            .finish_non_exhaustive()
    }
}

impl MioConnector {
    /// Creates a connector for an Arty worker.
    ///
    /// The scheduler dispatches blocking hostname lookups. The clock spaces
    /// address attempts.
    ///
    /// Every outbound connection enables `TCP_NODELAY`. Unset buffer sizes keep
    /// their operating-system defaults.
    ///
    /// # Examples
    ///
    /// ```
    /// use arty::task::Context;
    /// use arty_mio::{MioContext, MioOptions};
    /// use fetch_mio::{MioConnector, MioConnectorOptions};
    ///
    /// fn worker_connector(context: &Context) -> Result<MioConnector, arty::runtime::Error> {
    ///     Ok(MioConnector::new(
    ///         context
    ///             .io()
    ///             .context::<MioContext>(|| Ok(MioOptions::default()))?,
    ///         context.scheduler().clone(),
    ///         context.clock().clone(),
    ///         MioConnectorOptions::default(),
    ///     ))
    /// }
    /// ```
    #[must_use]
    #[inline]
    pub const fn new(context: ContextHandle<MioContext>, scheduler: Scheduler, clock: Clock, options: MioConnectorOptions) -> Self {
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

    /// Opens a raw TCP [`MioStream`] to `input`.
    ///
    /// Both supported schemes return an unencrypted stream. The successful
    /// outbound connection always enables `TCP_NODELAY`; unset buffer sizes keep
    /// their operating-system defaults.
    ///
    /// # Errors
    ///
    /// Returns non-recoverable failures for unsupported schemes. Reports DNS,
    /// runtime, and connection failures from the attempted operation.
    ///
    /// Dropping the connection future during hostname resolution prevents
    /// dialing. A DNS lookup already submitted to the blocking scheduler may
    /// continue running.
    async fn execute(&self, input: BaseUri) -> Self::Out {
        validate_scheme(&input)?;
        // #[gamma::skip(try.propagate_to_unwrap, reason = "validate_scheme restricts the URI to http or https, both of which always have an effective port.")]
        let port = input.try_effective_port()?;
        let dialer = MioDialer {
            context: &self.context,
            options: &self.options,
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

/// Configures outbound connections made by [`MioConnector`].
///
/// Outbound connections always enable `TCP_NODELAY`; callers cannot configure
/// that option. Both buffer sizes start unset. An unset buffer size keeps the
/// operating-system default.
///
/// # Examples
///
/// ```
/// use fetch_mio::MioConnectorOptions;
///
/// let options = MioConnectorOptions::default()
///     .receive_buffer_size(32_768)
///     .send_buffer_size(65_536);
/// ```
#[derive(Clone, Debug, Default, Eq, PartialEq)]
#[non_exhaustive]
pub struct MioConnectorOptions {
    /// Requested kernel receive buffer size (`SO_RCVBUF`), in bytes.
    ///
    /// The operating system may adjust the effective size. `None` leaves the
    /// operating-system default unchanged.
    pub receive_buffer_size: Option<u32>,
    /// Requested kernel send buffer size (`SO_SNDBUF`), in bytes.
    ///
    /// The operating system may adjust the effective size. `None` leaves the
    /// operating-system default unchanged.
    pub send_buffer_size: Option<u32>,
}

impl MioConnectorOptions {
    /// Sets the receive buffer size while `TCP_NODELAY` stays enabled.
    ///
    /// Requests the kernel receive buffer size through `SO_RCVBUF`, in bytes.
    /// The operating system may adjust the effective size. `None` leaves the
    /// operating-system default unchanged. `TCP_NODELAY` remains enabled and is
    /// not configurable through these options.
    ///
    /// # Examples
    ///
    /// ```
    /// use fetch_mio::MioConnectorOptions;
    ///
    /// let options = MioConnectorOptions::default().receive_buffer_size(32_768);
    /// ```
    #[must_use]
    #[inline]
    pub fn receive_buffer_size(mut self, size: impl Into<Option<u32>>) -> Self {
        self.receive_buffer_size = size.into();
        self
    }

    /// Sets the send buffer size while `TCP_NODELAY` stays enabled.
    ///
    /// Requests the kernel send buffer size through `SO_SNDBUF`, in bytes. The
    /// operating system may adjust the effective size. `None` leaves the
    /// operating-system default unchanged. `TCP_NODELAY` remains enabled and is
    /// not configurable through these options.
    ///
    /// # Examples
    ///
    /// ```
    /// use fetch_mio::MioConnectorOptions;
    ///
    /// let options = MioConnectorOptions::default().send_buffer_size(65_536);
    /// ```
    #[must_use]
    #[inline]
    pub fn send_buffer_size(mut self, size: impl Into<Option<u32>>) -> Self {
        self.send_buffer_size = size.into();
        self
    }
}

/// Supplies ordered addresses for the shared connection path.
///
/// Ref: `docs/implementation.md`, "Worker-bound construction and testability".
trait Resolver {
    /// Resolves an endpoint into a non-empty address set.
    fn resolve(&self, host: String, port: u16) -> impl Future<Output = Result<ResolvedAddresses>> + Send + 'static;
}

/// Starts one connection attempt for the shared race.
///
/// Ref: `docs/implementation.md`, "Worker-bound construction and testability".
trait Dialer {
    /// Stream produced by a successful attempt.
    type Stream;
    /// Future retained in the active-attempt set.
    type Future: Future<Output = StdResult<Self::Stream, AttemptFailure>> + Send + Unpin;

    /// Starts a nonblocking attempt for one address.
    fn connect(&self, address: SocketAddr) -> Self::Future;
}

/// Parses numeric hosts without DNS.
///
/// IPv6 accepts input with or without brackets; bracketed IPv4 does not parse.
/// Ref: `docs/implementation.md`, "Name resolution, address ordering, and deterministic failure identity".
fn parse_ip_literal(host: &str) -> Option<IpAddr> {
    if let Some(address) = host.strip_prefix('[').and_then(|rest| rest.strip_suffix(']')) {
        return address.parse::<Ipv6Addr>().ok().map(IpAddr::V6);
    }

    host.parse().ok()
}

/// Enforces the supported-scheme boundary before external I/O.
///
/// Ref: `docs/design.md`, "Scheme validation".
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

/// Resolves an endpoint and starts its connection race.
///
/// Ref: `docs/implementation.md`, "Worker-bound construction and testability".
async fn connect_with<R, D>(clock: &Clock, host: String, port: u16, resolver: &R, dialer: &D) -> Result<D::Stream>
where
    R: Resolver + Sync,
    D: Dialer + Sync,
    D::Stream: Send,
{
    let addresses = resolver.resolve(host, port).await?;
    race_connections(clock, addresses, dialer).await
}

/// Resolves host names on Arty's blocking pool.
///
/// Cancellation stops the connection path but cannot cancel a submitted
/// blocking lookup. Ref: `docs/implementation.md`, "Name resolution, address
/// ordering, and deterministic failure identity".
#[derive(Clone, Copy)]
struct SystemResolver<'a> {
    /// Starts blocking lookup tasks.
    scheduler: &'a Scheduler,
}

impl Resolver for SystemResolver<'_> {
    fn resolve(&self, host: String, port: u16) -> impl Future<Output = Result<ResolvedAddresses>> + Send + 'static {
        let scheduler = self.scheduler.clone();
        async move {
            scheduler
                .spawn_blocking(move || {
                    let addresses = (host.as_str(), port)
                        .to_socket_addrs()
                        .map_err(|error| dns_lookup_failure(host, port, error))?;
                    prepare_socket_addresses(addresses).map_err(|error| io_error(error, LABEL_DNS))
                })
                .await
                .map_err(blocking_join_error)?
        }
    }
}

/// Validates and orders resolver output before dialing.
///
/// Ref: `docs/implementation.md`, "Name resolution, address ordering, and deterministic failure identity".
fn prepare_socket_addresses(addresses: impl Iterator<Item = SocketAddr>) -> io::Result<ResolvedAddresses> {
    let addresses = addresses.collect::<Vec<_>>();
    let addresses = order_addresses(addresses);
    ResolvedAddresses::try_new(addresses)
}

/// Resumes task panics and labels other join failures as runtime errors.
fn blocking_join_error(error: JoinError) -> HttpError {
    if error.is_panic() {
        std::panic::resume_unwind(
            error
                .into_panic()
                .expect("JoinError::is_panic() returned true, so a panic payload is present"),
        );
    }

    HttpError::other(error, RecoveryInfo::unavailable(), LABEL_RUNTIME)
}

/// Removes duplicate addresses and interleaves address families.
///
/// The first unique address selects the leading family. Ref:
/// `docs/implementation.md`, "Name resolution, address ordering, and
/// deterministic failure identity".
fn order_addresses(mut addresses: Vec<SocketAddr>) -> Vec<SocketAddr> {
    // #[gamma::skip(call.replace_with_default, call_result.default, cond.always_false, expr.increment, reason = "Early return for zero or one address is a fast path; falling through to deduplication and interleaving returns the identical list.")]
    if address_ordering_is_unnecessary(addresses.len()) {
        return addresses;
    }

    // #[gamma::skip(literal.int_increment, reason = "Index 0 is always unique, so starting unique_len at 1 skips only the redundant first copy and yields the identical list.")]
    let mut unique_len = 0;
    for index in 0..addresses.len() {
        let address = addresses[index];
        if !addresses[..unique_len].contains(&address) {
            addresses[unique_len] = address;
            unique_len += 1;
        }
    }
    addresses.truncate(unique_len);

    // #[gamma::skip(cond.always_false, literal.int_decrement, literal.int_to_zero, relational.le_to_lt, reason = "This is an allocation fast path; every changed condition reaches the same stable ordering.")]
    if addresses.len() <= 2 {
        return addresses;
    }

    let has_ipv4 = addresses.iter().any(SocketAddr::is_ipv4);
    let has_ipv6 = addresses.iter().any(SocketAddr::is_ipv6);
    // #[gamma::skip(cond.always_false, logical.and_remove_left, logical.and_remove_right, logical.and_to_or, reason = "Early return for a single-family list is a fast path; interleaving with one empty iterator preserves the identical order.")]
    if !(has_ipv4 && has_ipv6) {
        return addresses;
    }

    let prefer_ipv6 = addresses.first().is_some_and(SocketAddr::is_ipv6);
    let mut ipv4 = addresses.iter().copied().filter(SocketAddr::is_ipv4);
    let mut ipv6 = addresses.iter().copied().filter(SocketAddr::is_ipv6);
    let mut ordered = Vec::with_capacity(addresses.len());

    while ordered.len() < addresses.len() {
        let before = ordered.len();
        let first = if prefer_ipv6 { ipv6.next() } else { ipv4.next() };
        let second = if prefer_ipv6 { ipv4.next() } else { ipv6.next() };
        ordered.extend(first);
        ordered.extend(second);
        debug_assert!(
            ordered.len() > before,
            "the disjoint IPv4 and IPv6 iterators must contain an address while unique addresses remain unordered"
        );
    }

    ordered
}

/// Reports whether an address list cannot be deduplicated or reordered.
const fn address_ordering_is_unnecessary(address_count: usize) -> bool {
    address_count <= 1
}

/// Compacts indexed failures into the public aggregate.
fn finish_failures(failures: Vec<Option<AttemptFailure>>) -> HttpError {
    connect_failures(failures.into_iter().flatten().collect())
}

/// Records one address-indexed failure after allocating its storage on demand.
fn record_failure(failures: &mut Vec<Option<AttemptFailure>>, address_count: usize, index: usize, error: AttemptFailure) {
    // #[gamma::skip(cond.always_true, reason = "Resizing an initialized failure vector to the same length is a no-op and preserves all indexed failures.")]
    if failures.is_empty() {
        // #[gamma::skip(expr.increment, reason = "One extra trailing None slot is discarded when failures are flattened.")]
        failures.resize_with(address_count, || None);
    }
    failures[index] = Some(error);
}

/// Owns active dial futures in launch order.
///
/// Ref: `docs/implementation.md`, "Staggered Happy Eyeballs loop and immediate cancellation".
struct Attempts<T, F> {
    /// Maximum number of slots required by the resolved address set.
    max_slots: usize,
    /// Active futures paired with their address indexes.
    slots: Vec<Option<(usize, F)>>,
    /// Number of occupied slots.
    active: usize,
    /// Relates the collection's stream type to its future output.
    _stream: PhantomData<fn() -> T>,
}

impl<T, F> Attempts<T, F>
where
    F: Future<Output = StdResult<T, AttemptFailure>> + Unpin,
{
    /// Retains the maximum slot count while deferring storage allocation.
    // #[gamma::skip(parameter.default_shadow, reason = "The maximum slot count is an allocation hint and does not affect attempt tracking.")]
    fn new(max_slots: usize) -> Self {
        Self {
            max_slots,
            slots: Vec::new(),
            active: 0,
            _stream: PhantomData,
        }
    }

    /// Appends a newly launched attempt and returns its active-set index.
    fn push(&mut self, attempt: (usize, F)) -> usize {
        // #[gamma::skip(cond.always_false, cond.always_true, cond.negate, stmt.delete_call, reason = "Deferring or repeating the reserve call changes only Vec capacity, not attempt tracking.")]
        if self.slots.is_empty() {
            self.slots.reserve(self.max_slots);
        }
        let index = self.slots.len();
        self.slots.push(Some(attempt));
        self.active += 1;
        index
    }

    /// Polls active attempts while skipping a future that was polled during launch.
    fn poll_next_excluding(
        &mut self,
        cx: &mut Context<'_>,
        excluded: Option<usize>,
    ) -> Poll<Option<(usize, StdResult<T, AttemptFailure>)>> {
        if self.active == 0 {
            return Poll::Ready(None);
        }

        for (index, slot) in self.slots.iter_mut().enumerate() {
            if Some(index) == excluded {
                continue;
            }
            let Some((address_index, future)) = slot else {
                continue;
            };
            if let Poll::Ready(result) = Pin::new(future).poll(cx) {
                let address_index = *address_index;
                // #[gamma::skip(assign_value.default, reason = "Option::default() is None, so replacing None with Default::default() is equivalent.")]
                *slot = None;
                self.active -= 1;
                return Poll::Ready(Some((address_index, result)));
            }
        }

        Poll::Pending
    }
}

/// Races resolved addresses with staggered Happy Eyeballs attempts.
///
/// Ref: `docs/implementation.md`, "Staggered Happy Eyeballs loop and immediate cancellation".
async fn race_connections<D>(clock: &Clock, addresses: ResolvedAddresses, dialer: &D) -> Result<D::Stream>
where
    D: Dialer + Sync,
    D::Stream: Send,
{
    let addresses = addresses.into_vec();

    if let [address] = addresses.as_slice() {
        return dial_single(dialer, *address).await;
    }

    // #[gamma::skip(expr.decrement, expr.increment, reason = "Capacity is an allocation hint and does not affect observable race behavior.")]
    let mut attempts = Attempts::new(addresses.len());
    let mut failures: Vec<Option<AttemptFailure>> = Vec::new();
    let initial = poll_fn(|cx| Poll::Ready(launch(&mut attempts, 0, addresses[0], dialer, clock, cx))).await;
    let mut last_launch_started_at = initial.started_at;
    let (mut newly_launched, mut next_launch_deadline) = match initial.state {
        LaunchState::Pending { slot } => (Some(slot), launch_deadline(initial.started_at, CONNECTION_ATTEMPT_DELAY)),
        LaunchState::Completed(Ok(stream)) => return Ok(stream),
        LaunchState::Completed(Err(error)) => {
            // #[gamma::skip(expr.increment, reason = "One extra trailing None slot is discarded when failures are flattened.")]
            record_failure(&mut failures, addresses.len(), 0, error);
            (None, launch_deadline(initial.started_at, MIN_CONNECTION_ATTEMPT_DELAY))
        }
    };
    let mut delay = None;
    let mut next = 1;

    while next < addresses.len() {
        let event = poll_fn(|cx| poll_launch_event(&mut attempts, &mut delay, &mut newly_launched, cx, clock, next_launch_deadline)).await;

        if let LaunchEvent::AttemptCompleted(index, result) = event {
            match result {
                Ok(stream) => return Ok(stream),
                Err(error) => {
                    // #[gamma::skip(call_result.default, expr.increment, reason = "The default result of a unit-returning call still executes the call, and one extra trailing None is discarded when failures are flattened.")]
                    record_failure(&mut failures, addresses.len(), index, error);
                    next_launch_deadline = next_launch_deadline.min(launch_deadline(last_launch_started_at, MIN_CONNECTION_ATTEMPT_DELAY));
                    delay = None;
                }
            }
            continue;
        }

        let outcome = poll_fn(|cx| Poll::Ready(launch(&mut attempts, next, addresses[next], dialer, clock, cx))).await;
        last_launch_started_at = outcome.started_at;
        next += 1;
        match outcome.state {
            LaunchState::Pending { slot } => {
                newly_launched = Some(slot);
                next_launch_deadline = launch_deadline(outcome.started_at, CONNECTION_ATTEMPT_DELAY);
            }
            LaunchState::Completed(Ok(stream)) => return Ok(stream),
            LaunchState::Completed(Err(error)) => {
                next_launch_deadline = launch_deadline(outcome.started_at, MIN_CONNECTION_ATTEMPT_DELAY);
                // #[gamma::skip(call_result.default, expr.increment, reason = "The default result of a unit-returning call still executes the call, and one extra trailing None is discarded when failures are flattened.")]
                record_failure(&mut failures, addresses.len(), next - 1, error);
            }
        }
        delay = None;
    }

    // Drop the stagger timer once every address has been launched so no timer
    // remains registered while draining the remaining in-flight attempts.
    drop(delay);

    while let Some((index, result)) = poll_fn(|cx| attempts.poll_next_excluding(cx, newly_launched.take())).await {
        match result {
            Ok(stream) => return Ok(stream),
            Err(error) => {
                // #[gamma::skip(expr.increment, reason = "One extra trailing None slot is discarded when failures are flattened.")]
                record_failure(&mut failures, addresses.len(), index, error);
            }
        }
    }
    Err(finish_failures(failures))
}

/// Calculates an absolute launch deadline from the small fixed pacing delays.
fn launch_deadline(started_at: Instant, delay: Duration) -> Instant {
    started_at
        .checked_add(delay)
        .expect("the fixed subsecond connection-attempt delay cannot overflow a runtime Instant")
}

/// Selects whether the launch loop records an attempt or starts another one.
enum LaunchEvent<S> {
    /// One active attempt completed.
    AttemptCompleted(usize, StdResult<S, AttemptFailure>),
    /// The timer expired or the active set became empty.
    LaunchNext,
}

/// Gives completed attempts precedence over the stagger timer.
fn poll_launch_event<T, F>(
    attempts: &mut Attempts<T, F>,
    delay: &mut Option<Delay>,
    newly_launched: &mut Option<usize>,
    cx: &mut Context<'_>,
    clock: &Clock,
    next_launch_deadline: Instant,
) -> Poll<LaunchEvent<T>>
where
    F: Future<Output = StdResult<T, AttemptFailure>> + Unpin,
{
    if let Poll::Ready(Some((index, result))) = attempts.poll_next_excluding(cx, newly_launched.take()) {
        return Poll::Ready(LaunchEvent::AttemptCompleted(index, result));
    }

    // #[gamma::skip(cond.always_true, reason = "Reusing the armed delay avoids recreating and re-registering a timer on every repoll before the deadline. Single-threaded frozen-clock tests cannot observe the preemption gap between creating and polling a replacement delay.")]
    if delay.is_none() {
        let now = clock.instant();
        let remaining = next_launch_deadline.saturating_duration_since(now);
        if remaining.is_zero() {
            return Poll::Ready(LaunchEvent::LaunchNext);
        }
        *delay = Some(clock.delay(remaining));
    }

    if Pin::new(delay.as_mut().expect("the lazy delay is armed above when it was previously absent"))
        .poll(cx)
        .is_ready()
    {
        return Poll::Ready(LaunchEvent::LaunchNext);
    }

    Poll::Pending
}

/// Connects one address without the multi-address race.
///
/// Ref: `docs/implementation.md`, "Name resolution, address ordering, and deterministic failure identity".
async fn dial_single<D>(dialer: &D, address: SocketAddr) -> Result<D::Stream>
where
    D: Dialer + Sync,
    D::Stream: Send,
{
    dialer.connect(address).await.map_err(finish_single_failure)
}

/// Builds the aggregate error for one failed attempt.
fn finish_single_failure(error: AttemptFailure) -> HttpError {
    connect_failures(vec![error])
}

/// Captures the state and start time of one immediately polled attempt.
struct LaunchOutcome<S> {
    /// Timestamp recorded right after the initial poll.
    started_at: Instant,
    /// Immediate state from starting the attempt.
    state: LaunchState<S>,
}

/// Represents whether a launched attempt retained a slot or completed.
enum LaunchState<S> {
    /// The attempt remains active in the selected slot.
    Pending { slot: usize },
    /// The immediate poll completed with the selected result.
    Completed(StdResult<S, AttemptFailure>),
}

/// Starts and immediately polls one address attempt, retaining it only while pending.
fn launch<D>(
    attempts: &mut Attempts<D::Stream, D::Future>,
    index: usize,
    address: SocketAddr,
    dialer: &D,
    clock: &Clock,
    cx: &mut Context<'_>,
) -> LaunchOutcome<D::Stream>
where
    D: Dialer,
{
    let mut future = dialer.connect(address);
    let poll = Pin::new(&mut future).poll(cx);
    let started_at = clock.instant();
    let state = match poll {
        Poll::Pending => LaunchState::Pending {
            slot: attempts.push((index, future)),
        },
        Poll::Ready(result) => LaunchState::Completed(result),
    };
    LaunchOutcome { started_at, state }
}

/// Starts production attempts from the connector's worker state.
///
/// Ref: `docs/implementation.md`, "Staggered Happy Eyeballs loop and immediate cancellation".
struct MioDialer<'a> {
    /// Registers attempted sockets with the worker driver.
    context: &'a MioContext,
    /// Buffer settings borrowed for each attempt.
    options: &'a MioConnectorOptions,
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

/// Owns one Mio TCP connection attempt.
///
/// Ref: `docs/implementation.md`, "Socket option staging and nonblocking
/// connect completion".
struct MioConnectFuture<'a> {
    /// Target address.
    address: SocketAddr,
    /// Buffer settings staged around registration.
    options: &'a MioConnectorOptions,
    /// Carries registration ownership through the attempt.
    state: MioConnectState<'a>,
}

/// Tracks ownership during one Mio connection attempt.
///
/// Ref: `docs/implementation.md`, "Staggered Happy Eyeballs loop and immediate cancellation".
enum MioConnectState<'a> {
    /// Context ready to create a socket.
    Start(&'a MioContext),
    /// Registered socket awaiting handshake completion.
    Connecting(Registered<TcpStream>),
    /// Terminal state after completion.
    Done,
}

impl Future for MioConnectFuture<'_> {
    type Output = StdResult<MioStream, AttemptFailure>;

    #[expect(clippy::panic, reason = "polling a completed private future violates its Future lifecycle")]
    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        let mut registration = match replace(&mut this.state, MioConnectState::Done) {
            MioConnectState::Start(context) => match start_connection(context, this.address, this.options) {
                Ok(registration) => registration,
                Err(error) => return Poll::Ready(Err(error)),
            },
            MioConnectState::Connecting(registration) => registration,
            MioConnectState::Done => panic!("{} was polled after it returned Ready", std::any::type_name::<Self>()),
        };

        match poll_complete_connect(&mut registration, cx) {
            Poll::Ready(Ok(())) => {}
            Poll::Ready(Err(error)) => {
                return Poll::Ready(Err(connect_attempt_failure(this.address, error)));
            }
            Poll::Pending => {
                this.state = MioConnectState::Connecting(registration);
                return Poll::Pending;
            }
        }

        Poll::Ready(finish_connection(registration, this.address))
    }
}

/// Creates and registers one nonblocking TCP connection.
///
/// Ref: `docs/implementation.md`, "Socket option staging and nonblocking
/// connect completion".
#[cfg_attr(coverage_nightly, coverage(off))]
fn start_connection(
    context: &MioContext,
    address: SocketAddr,
    options: &MioConnectorOptions,
) -> StdResult<Registered<TcpStream>, AttemptFailure> {
    // #[gamma::skip(try.propagate_to_unwrap, reason = "The OS controls immediate TCP connect failures and provides no deterministic fault injection.")]
    let stream = TcpStream::connect(address).map_err(|error| AttemptFailure::from_connect_io(address, error))?;
    // #[gamma::skip(try.propagate_to_unwrap, reason = "The OS controls socket-option rejection without deterministic fault injection.")]
    apply_buffer_options(&stream, options).map_err(|error| AttemptFailure::from_socket_option(address, error))?;
    context
        .register(stream, Interest::READABLE | Interest::WRITABLE)
        .map_err(|error| AttemptFailure::from_registration(address, error))
}

/// Creates the stream from a completed connection.
///
/// Ref: `docs/implementation.md`, "Socket option staging and nonblocking
/// connect completion".
fn finish_connection(registration: Registered<TcpStream>, address: SocketAddr) -> StdResult<MioStream, AttemptFailure> {
    let source = registration
        .source()
        .map_err(|error| AttemptFailure::from_closed_registration(address, error))?;
    // #[gamma::skip(try.propagate_to_unwrap, reason = "Enabling TCP_NODELAY on a connected loopback socket cannot fail deterministically; error mapping is tested through apply_no_delay_with.")]
    apply_no_delay_with(address, |enabled| source.set_nodelay(enabled))?;

    Ok(MioStream::new(registration))
}

/// Applies configured receive and send buffer sizes.
// #[gamma::skip(fn_value.ok, reason = "apply_buffer_options is the thin SockRef OS setsockopt boundary; option dispatch and error mapping are tested through apply_buffer_options_with.")]
fn apply_buffer_options(stream: &TcpStream, options: &MioConnectorOptions) -> StdResult<(), SocketOptionFailure> {
    let socket = SockRef::from(stream);
    apply_buffer_options_with(
        options,
        |size| socket.set_recv_buffer_size(size),
        |size| socket.set_send_buffer_size(size),
    )
}

/// Applies configured buffer sizes through injected operations.
fn apply_buffer_options_with(
    options: &MioConnectorOptions,
    set_receive_buffer_size: impl FnOnce(usize) -> io::Result<()>,
    set_send_buffer_size: impl FnOnce(usize) -> io::Result<()>,
) -> StdResult<(), SocketOptionFailure> {
    if let Some(size) = options.receive_buffer_size {
        let size = size as usize;
        set_receive_buffer_size(size).map_err(|error| SocketOptionFailure::receive_buffer_size(size, error))?;
    }
    if let Some(size) = options.send_buffer_size {
        let size = size as usize;
        set_send_buffer_size(size).map_err(|error| SocketOptionFailure::send_buffer_size(size, error))?;
    }
    Ok(())
}

/// Enables low-latency writes through an injected socket operation.
fn apply_no_delay_with(address: SocketAddr, set_no_delay: impl FnOnce(bool) -> io::Result<()>) -> StdResult<(), AttemptFailure> {
    // Low-latency writes matter for the connector's small request workload;
    // see docs/design.md, "Socket options", for the unconditional policy.
    set_no_delay(true).map_err(|error| AttemptFailure::from_socket_option(address, SocketOptionFailure::no_delay(error)))
}

/// Waits for a registered TCP handshake to complete.
fn poll_complete_connect(registration: &mut Registered<TcpStream>, context: &mut Context<'_>) -> Poll<StdResult<(), ConnectError>> {
    poll_complete_connect_with(registration, context)
}

/// Preserves the connector stage when a pending connection fails.
fn connect_attempt_failure(address: SocketAddr, error: ConnectError) -> AttemptFailure {
    match error {
        ConnectError::Io(error) => AttemptFailure::from_connect_io(address, error),
        ConnectError::RegistrationClosed(error) => AttemptFailure::from_closed_registration(address, error),
    }
}

/// Exposes socket operations needed to complete a connection.
///
/// Ref: `docs/implementation.md`, "Socket option staging and nonblocking
/// connect completion".
trait ConnectSocket {
    /// Polls for write readiness.
    fn poll_write_ready(&mut self, context: &mut Context<'_>) -> Poll<StdResult<(), ConnectError>>;

    /// Inspects the connection state after readiness.
    fn check_connect(&self) -> ConnectStep;
}

impl ConnectSocket for Registered<TcpStream> {
    fn poll_write_ready(&mut self, context: &mut Context<'_>) -> Poll<StdResult<(), ConnectError>> {
        Self::poll_write_ready(self, context).map(|result| result.map_err(ConnectError::RegistrationClosed))
    }

    fn check_connect(&self) -> ConnectStep {
        let source = match self.source() {
            Ok(source) => source,
            Err(error) => return ConnectStep::Fail(ConnectError::RegistrationClosed(error)),
        };

        check_connect_with_try_io(
            |operation| source.try_io(operation),
            || evaluate_connect_step(source.take_error(), || source.peer_addr()),
        )
    }
}

/// Runs a connection check through Mio so readiness can be re-armed.
///
/// `Wait` becomes `WouldBlock`, which makes Mio re-arm stateful selectors.
/// A non-`WouldBlock` error from Mio propagates as a connection failure.
fn check_connect_with_try_io(
    try_io: impl FnOnce(&mut dyn FnMut() -> io::Result<ConnectStep>) -> io::Result<ConnectStep>,
    mut evaluate: impl FnMut() -> ConnectStep,
) -> ConnectStep {
    match try_io(&mut || match evaluate() {
        ConnectStep::Wait => Err(io::ErrorKind::WouldBlock.into()),
        step => Ok(step),
    }) {
        Ok(step) => step,
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => ConnectStep::Wait,
        Err(error) => ConnectStep::Fail(ConnectError::Io(error)),
    }
}

/// Polls readiness and socket state until connection completion.
///
/// Ref: `docs/implementation.md`, "Socket option staging and nonblocking
/// connect completion".
fn poll_complete_connect_with(socket: &mut impl ConnectSocket, context: &mut Context<'_>) -> Poll<StdResult<(), ConnectError>> {
    #[cfg(test)]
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
                    #[cfg(test)]
                    {
                        assert!(
                            interrupts < MAX_INTERRUPT_RETRIES,
                            "connection check exceeded {MAX_INTERRUPT_RETRIES} consecutive interrupted retries"
                        );
                        interrupts = interrupts.saturating_add(1);
                    }
                    // #[gamma::skip(loop.delete_continue, reason = "This is the final statement in the inner loop arm, so deleting continue produces identical control flow.")]
                    #[expect(
                        clippy::needless_continue,
                        reason = "coverage-gate filters the test-only block, leaving this production statement to exercise the retry arm"
                    )]
                    continue;
                }
                ConnectStep::Wait => {
                    #[cfg(test)]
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

/// Represents a failure while completing one pending connection.
enum ConnectError {
    /// The socket reported an I/O failure.
    Io(io::Error),
    /// The Mio registration closed while the connection was pending.
    RegistrationClosed(RegistrationClosed),
}

/// Selects the next action after a connection-state check.
enum ConnectStep {
    /// Completes the connection.
    Ready,
    /// Repeats the state check.
    Retry,
    /// Waits for readiness.
    Wait,
    /// Completes the attempt with an error.
    Fail(ConnectError),
}

/// Evaluates socket error and peer-address results.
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

/// Maps a connection error to the next state-machine step.
fn connect_step_from_error(error: io::Error) -> ConnectStep {
    if error.kind() == io::ErrorKind::Interrupted {
        ConnectStep::Retry
    } else if is_connect_pending(&error) {
        ConnectStep::Wait
    } else {
        ConnectStep::Fail(ConnectError::Io(error))
    }
}

/// Reports whether an I/O error means that connection remains pending.
fn is_connect_pending(error: &io::Error) -> bool {
    matches!(error.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::NotConnected) || is_in_progress(error)
}

#[cfg(unix)]
/// Checks for the Unix in-progress connection code.
fn is_in_progress(error: &io::Error) -> bool {
    error.raw_os_error() == Some(libc::EINPROGRESS)
}

#[cfg(windows)]
/// Checks for the Windows in-progress connection code.
fn is_in_progress(error: &io::Error) -> bool {
    // Defined in Windows `WinError.h` under Windows Sockets Error Codes.
    const WSAEINPROGRESS: i32 = 10_036;
    error.raw_os_error() == Some(WSAEINPROGRESS)
}

#[cfg(not(any(unix, windows)))]
/// Reports no platform-specific connection code.
const fn is_in_progress(_error: &io::Error) -> bool {
    false
}

/// Enforces the resolver result's non-empty invariant.
mod resolved_addresses {
    use std::any::type_name;
    use std::net::SocketAddr;
    use std::{fmt, io};

    use crate::error::NoSocketAddresses;

    /// Holds a non-empty address list in the resolver's supplied order.
    pub(super) struct ResolvedAddresses {
        /// Non-empty socket addresses in supplied order.
        addresses: Vec<SocketAddr>,
    }

    impl fmt::Debug for ResolvedAddresses {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.debug_struct(type_name::<Self>()).field("count", &self.addresses.len()).finish()
        }
    }

    impl ResolvedAddresses {
        /// Validates that the resolver supplied at least one address.
        pub(super) fn try_new(addresses: Vec<SocketAddr>) -> io::Result<Self> {
            if addresses.is_empty() {
                return Err(io::Error::new(io::ErrorKind::AddrNotAvailable, NoSocketAddresses::new()));
            }

            Ok(Self { addresses })
        }

        /// Consumes the validated wrapper for the connection race.
        pub(super) fn into_vec(self) -> Vec<SocketAddr> {
            self.addresses
        }
    }
}

#[cfg(any(test, feature = "private-test-util"))]
#[doc(hidden)]
#[cfg_attr(
    not(feature = "private-test-util"),
    expect(
        dead_code,
        unreachable_pub,
        reason = "the normal feature build re-exports this module while unit tests compile it privately"
    )
)]
#[cfg_attr(coverage_nightly, coverage(off))] // Benchmark harness scaffolding is not production runtime behavior.
/// Provides a controlled harness for connector benchmarks.
pub mod benchmark {
    use std::any::type_name;
    use std::hint::black_box;
    use std::net::SocketAddr;
    use std::pin::{Pin, pin};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::task::{Context, Poll, Waker};
    use std::time::Duration;
    use std::{fmt, io};

    use http_extensions::Result;
    use tick::{Clock, ClockControl};

    use crate::connector::{
        CONNECTION_ATTEMPT_DELAY, Dialer, MIN_CONNECTION_ATTEMPT_DELAY, ResolvedAddresses, Resolver, StdResult, connect_with,
        prepare_socket_addresses,
    };
    use crate::error::AttemptFailure;

    /// Selects a deterministic connector benchmark path.
    #[derive(Clone, Copy, Debug)]
    pub enum Scenario {
        /// Connects one address immediately.
        OneAddress,
        /// Completes the first address attempt immediately.
        TwoAddressesFirstSuccess,
        /// Launches the second address after the stagger delay.
        DelayedSecondLaunch,
        /// Fails the first address, then connects the second.
        FastFailureThenSuccess,
        /// Fails every resolved attempt.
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
            // #[gamma::skip(collection.reverse_array, literal.int_decrement, literal.int_increment, literal.int_to_one, literal.int_to_zero, reason = "In-memory benchmark scripts index attempts by launch order, not by the documentation address value.")]
            let first = SocketAddr::from(([192, 0, 2, 1], 443));
            if matches!(self, Self::OneAddress) {
                vec![first]
            } else {
                // #[gamma::skip(collection.reverse_array, literal.int_decrement, literal.int_increment, literal.int_to_one, literal.int_to_zero, reason = "In-memory benchmark scripts index attempts by launch order, not by the documentation address value.")]
                let second = SocketAddr::from(([0x2001, 0xdb8, 0, 0, 0, 0, 0, 1], 443));
                // #[gamma::skip(collection.reverse_vec, reason = "In-memory benchmark scripts index attempts by launch order, not by the socket address value.")]
                vec![first, second]
            }
        }

        const fn delay_advance(self) -> Option<Duration> {
            match self {
                Self::DelayedSecondLaunch => Some(CONNECTION_ATTEMPT_DELAY),
                Self::FastFailureThenSuccess | Self::AllFailures => Some(MIN_CONNECTION_ATTEMPT_DELAY),
                Self::OneAddress | Self::TwoAddressesFirstSuccess => None,
            }
        }

        #[cfg_attr(coverage_nightly, coverage(off))]
        const fn pending_diagnostic(self) -> &'static str {
            match self {
                Self::OneAddress | Self::TwoAddressesFirstSuccess => "attempt 0 is scripted to succeed immediately",
                Self::FastFailureThenSuccess => {
                    "attempt 0 is scripted to fail immediately, the minimum launch floor expires, and attempt 1 succeeds"
                }
                Self::AllFailures => "attempt 0 is scripted to fail immediately, the minimum launch floor expires, and attempt 1 fails",
                Self::DelayedSecondLaunch => "the Happy Eyeballs delay launches attempt 1, which is scripted to succeed immediately",
            }
        }
    }

    /// Retains the state for one benchmark iteration.
    pub struct Harness {
        /// Selects the benchmark path.
        scenario: Scenario,
        /// Advances the controlled clock.
        control: ClockControl,
        /// Supplies deterministic time.
        clock: Clock,
        /// Produces scenario addresses.
        resolver: ScriptedResolver,
        /// Produces scripted connection attempts.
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
        /// Prepares a benchmark harness for one scenario.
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

    /// Retains one benchmark result.
    pub struct Output {
        /// Retains prepared fixtures.
        harness: Harness,
        /// Stores the scripted connector outcome.
        result: Result<usize>,
        /// Counts started attempts.
        launches: usize,
    }

    impl fmt::Debug for Output {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.debug_struct(type_name::<Self>())
                .field("harness", &self.harness)
                .field("connected", &self.result.is_ok())
                .field("launches", &self.launches)
                .finish()
        }
    }

    impl Output {
        /// Returns the number of attempts started.
        #[must_use]
        pub const fn launches(&self) -> usize {
            self.launches
        }

        /// Reports whether the run connected.
        #[must_use]
        pub const fn succeeded(&self) -> bool {
            self.result.is_ok()
        }

        /// Keeps the retained state and result observable to the benchmark.
        // #[gamma::skip(fn_value.unit, stmt.delete_call, reason = "Black-box retention intentionally has no observable behavior.")]
        pub fn retain(self) {
            black_box(self.harness);
            let _ = black_box(self.result);
        }
    }

    /// Runs one connector benchmark iteration.
    ///
    /// # Panics
    ///
    /// Panics if the scenario remains pending after any configured time advance.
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

    /// Polls a benchmark future and advances time when the scenario requires it.
    pub(super) fn poll_benchmark<T>(scenario: Scenario, control: &ClockControl, mut future: Pin<&mut impl Future<Output = T>>) -> T {
        match poll(future.as_mut()) {
            Poll::Ready(output) => output,
            Poll::Pending => {
                if let Some(advance) = scenario.delay_advance() {
                    control.advance(advance);
                    expect_ready(scenario, poll(future.as_mut()))
                } else {
                    unexpected_pending(scenario)
                }
            }
        }
    }

    /// Polls a future with a no-op waker.
    fn poll<F: Future>(future: Pin<&mut F>) -> Poll<F::Output> {
        future.poll(&mut Context::from_waker(Waker::noop()))
    }

    #[cfg_attr(coverage_nightly, coverage(off))]
    /// Extracts a ready benchmark result.
    fn expect_ready<T>(scenario: Scenario, poll: Poll<T>) -> T {
        match poll {
            Poll::Ready(value) => value,
            Poll::Pending => unexpected_pending(scenario),
        }
    }

    #[expect(clippy::panic, reason = "benchmark scripts fail fast when production behavior changes")]
    #[cfg_attr(coverage_nightly, coverage(off))]
    /// Reports an unexpected pending benchmark state.
    fn unexpected_pending(scenario: Scenario) -> ! {
        panic!(
            "scenario {scenario:?} remained pending even though {}",
            scenario.pending_diagnostic()
        )
    }

    /// Supplies addresses selected by the benchmark scenario.
    struct ScriptedResolver {
        /// Selects ordered resolver output.
        scenario: Scenario,
    }

    impl Resolver for ScriptedResolver {
        fn resolve(&self, _host: String, _port: u16) -> impl Future<Output = Result<ResolvedAddresses>> + Send + 'static {
            let scenario = self.scenario;
            async move {
                prepare_socket_addresses(scenario.addresses().into_iter())
                    .map_err(|error| crate::error::io_error(error, crate::error::LABEL_DNS))
            }
        }
    }

    /// Selects one scripted attempt outcome.
    #[derive(Clone, Copy, Debug)]
    enum AttemptScript {
        /// Keeps the attempt pending.
        Pending,
        /// Completes successfully.
        Success,
        /// Completes with a connection failure.
        Failure,
    }

    /// Starts benchmark attempts in script order.
    struct ScriptedDialer {
        /// Selects results in launch order.
        scripts: &'static [AttemptScript],
        /// Counts launches after synchronous benchmark polling.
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
    #[expect(
        clippy::panic,
        reason = "benchmark scripts fail fast when connector launches exceed the scenario definition"
    )]
    /// Reports a launch that exceeds the scenario script.
    // #[gamma::skip(parameter.default_shadow, reason = "The overflow helper is reachable only when benchmark scripts and scenario addresses disagree, in which case its panic is diagnostic.")]
    fn script_overflow(script_count: usize, index: usize, address: SocketAddr) -> ! {
        panic!("the scenario contains only {script_count} scripts and cannot launch attempt {index} for {address}")
    }

    /// Represents one scripted connection attempt.
    struct ScriptedAttempt {
        /// Target used in failure diagnostics.
        address: SocketAddr,
        /// Value returned on success.
        index: usize,
        /// Selects the produced result.
        script: AttemptScript,
    }

    impl Future for ScriptedAttempt {
        type Output = StdResult<usize, AttemptFailure>;

        fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Self::Output> {
            match self.script {
                AttemptScript::Pending => Poll::Pending,
                AttemptScript::Success => Poll::Ready(Ok(self.index)),
                AttemptScript::Failure => Poll::Ready(Err(AttemptFailure::from_connect_io(
                    self.address,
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
    use std::iter::{empty, once, repeat_with};
    use std::net::{TcpListener, TcpStream as StdTcpStream};
    use std::pin::pin;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::task::{Wake, Waker};

    use arty::runtime::Runtime;
    use arty_io_core::{Driver, IoContext};
    use arty_mio::MioOptions;
    use future_assert::FutureTestExt as _;
    use futures::executor::block_on;
    use ohno::Labeled as _;
    use recoverable::{Recovery as _, RecoveryKind};
    use tick::ClockControl;

    use super::*;
    use crate::error::{AttemptPhase, ConnectFailures, NoSocketAddresses, SocketOptionSetting};
    use crate::testing::manual_driver;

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
        assert_eq!(
            order_addresses(vec![v4_a, v4_b, v4_c]),
            vec![v4_a, v4_b, v4_c],
            "single-family resolver order must survive the allocation fast path"
        );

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
        assert_eq!(order_addresses(vec![v4_a, v4_a, v4_b]), vec![v4_a, v4_b]);
    }

    #[test]
    fn address_order_interleaves_three_addresses() {
        let v4_a = "127.0.0.1:80".parse().unwrap();
        let v4_b = "127.0.0.2:80".parse().unwrap();
        let v6_a = "[::1]:80".parse().unwrap();

        assert_eq!(order_addresses(vec![v4_a, v4_b, v6_a]), vec![v4_a, v6_a, v4_b]);
    }

    #[test]
    fn address_order_returns_singleton_in_place() {
        let address = "192.0.2.1:443".parse().unwrap();
        let input = vec![address];
        let pointer = input.as_ptr();

        assert!(address_ordering_is_unnecessary(0));
        assert!(address_ordering_is_unnecessary(1));
        assert!(!address_ordering_is_unnecessary(2));

        let output = order_addresses(input);

        assert_eq!(output.as_ptr(), pointer);
        assert_eq!(output, vec![address]);
    }

    #[test]
    fn attempts_skip_an_excluded_active_attempt() {
        let address = "192.0.2.1:443".parse().unwrap();
        let failure = scripted_failure(address, FailureStage::Connect, io::ErrorKind::ConnectionRefused);
        let mut attempts = Attempts::new(2);
        assert_eq!(attempts.push((0, ScriptedAttemptFuture::Ready(Some(Err(failure))))), 0);
        assert_eq!(attempts.push((1, ScriptedAttemptFuture::Ready(Some(Ok("second"))))), 1);

        let (index, result) = attempts
            .poll_next_excluding(&mut Context::from_waker(Waker::noop()), Some(0))
            .unwrap_ready()
            .unwrap();

        assert_eq!(index, 1);
        assert_eq!(result.unwrap(), "second");
    }

    #[test]
    fn attempts_continue_after_a_completed_slot() {
        let first = ManualAttempt::new();
        let second = ManualAttempt::new();
        let mut attempts = Attempts::new(2);
        attempts.push((0, ScriptedAttemptFuture::Pending(first.future())));
        attempts.push((1, ScriptedAttemptFuture::Pending(second.future())));
        first.set_ready();
        second.set_ready();

        let (index, result) = attempts
            .poll_next_excluding(&mut Context::from_waker(Waker::noop()), None)
            .unwrap_ready()
            .unwrap();
        assert_eq!(index, 0);
        assert_eq!(result.unwrap(), "first");

        let (index, result) = attempts
            .poll_next_excluding(&mut Context::from_waker(Waker::noop()), Some(0))
            .unwrap_ready()
            .unwrap();
        assert_eq!(index, 1);
        assert_eq!(result.unwrap(), "first");
    }

    #[test]
    fn final_drain_preserves_every_asynchronous_failure() {
        let dialer = ScriptedDialer::new(vec![
            AttemptScript::FailureAfterPolls(2, FailureStage::Connect, io::ErrorKind::TimedOut),
            AttemptScript::FailureAfterPolls(1, FailureStage::Connect, io::ErrorKind::ConnectionRefused),
        ]);
        let control = ClockControl::new();
        let clock = control.to_clock();
        let mut future = pin!(race_connections(&clock, resolved(addresses()), &dialer));

        assert!(poll(future.as_mut()).is_pending());
        control.advance(CONNECTION_ATTEMPT_DELAY);
        let error = poll(future.as_mut()).unwrap_ready().unwrap_err();
        let aggregate = error.source().unwrap().downcast_ref::<ConnectFailures>().unwrap();
        let failures = aggregate.failures();
        assert_eq!(failures.len(), 2);
        assert_eq!(
            failures[0].source().unwrap().downcast_ref::<io::Error>().unwrap().kind(),
            io::ErrorKind::TimedOut
        );
        assert_eq!(
            failures[1].source().unwrap().downcast_ref::<io::Error>().unwrap().kind(),
            io::ErrorKind::ConnectionRefused
        );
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
    fn connect_try_io_converts_wait_to_would_block() {
        let step = check_connect_with_try_io(
            |operation| {
                let result = operation();
                assert!(matches!(
                    &result,
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock
                ));
                result
            },
            || ConnectStep::Wait,
        );

        assert!(matches!(step, ConnectStep::Wait));
    }

    #[test]
    fn connect_try_io_propagates_selector_errors() {
        let step = check_connect_with_try_io(
            |operation| {
                assert!(operation().is_err());
                Err(io::ErrorKind::PermissionDenied.into())
            },
            || ConnectStep::Wait,
        );

        let ConnectStep::Fail(ConnectError::Io(error)) = step else {
            panic!("expected an I/O failure")
        };
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    }

    #[test]
    fn connect_try_io_preserves_ready_step() {
        let step = check_connect_with_try_io(|operation| operation(), || ConnectStep::Ready);

        assert!(matches!(step, ConnectStep::Ready));
    }

    #[test]
    fn connect_try_io_preserves_failure_step() {
        let step = check_connect_with_try_io(
            |operation| operation(),
            || ConnectStep::Fail(ConnectError::Io(io::ErrorKind::ConnectionRefused.into())),
        );

        let ConnectStep::Fail(ConnectError::Io(error)) = step else {
            panic!("expected an I/O failure")
        };
        assert_eq!(error.kind(), io::ErrorKind::ConnectionRefused);
    }

    #[test]
    fn retry_rechecks_socket_without_polling_readiness_again() {
        let mut socket = ScriptedConnectSocket::new([Poll::Ready(Ok(()))], [ConnectStep::Retry, ConnectStep::Ready]);

        assert!(matches!(
            poll_complete_connect_with(&mut socket, &mut Context::from_waker(Waker::noop())),
            Poll::Ready(Ok(()))
        ));
        socket.assert_exhausted();
    }

    #[test]
    #[should_panic(expected = "consecutive interrupted retries")]
    fn retry_burst_has_deterministic_progress_bound() {
        let mut socket = ScriptedConnectSocket::new(
            [Poll::Ready(Ok(()))],
            repeat_with(|| ConnectStep::Retry).take(usize::from(MAX_INTERRUPT_RETRIES) + 1),
        );

        _ = poll_complete_connect_with(&mut socket, &mut Context::from_waker(Waker::noop()));
    }

    #[test]
    fn bounded_retry_burst_succeeds() {
        let mut socket = ScriptedConnectSocket::new(
            [Poll::Ready(Ok(()))],
            repeat_with(|| ConnectStep::Retry)
                .take(usize::from(MAX_INTERRUPT_RETRIES))
                .chain(once(ConnectStep::Ready)),
        );

        assert!(matches!(
            poll_complete_connect_with(&mut socket, &mut Context::from_waker(Waker::noop())),
            Poll::Ready(Ok(()))
        ));
        socket.assert_exhausted();
    }

    #[test]
    fn wait_resets_interrupted_retry_budget() {
        let mut socket = ScriptedConnectSocket::new(
            [Poll::Ready(Ok(())), Poll::Ready(Ok(()))],
            [ConnectStep::Retry, ConnectStep::Wait]
                .into_iter()
                .chain(repeat_with(|| ConnectStep::Retry).take(usize::from(MAX_INTERRUPT_RETRIES)))
                .chain(once(ConnectStep::Ready)),
        );

        assert!(matches!(
            poll_complete_connect_with(&mut socket, &mut Context::from_waker(Waker::noop())),
            Poll::Ready(Ok(()))
        ));
        socket.assert_exhausted();
    }

    #[test]
    fn wait_polls_readiness_again_without_rechecking_socket() {
        let mut socket = ScriptedConnectSocket::new([Poll::Ready(Ok(())), Poll::Pending], [ConnectStep::Wait]);

        assert!(poll_complete_connect_with(&mut socket, &mut Context::from_waker(Waker::noop())).is_pending());
        socket.assert_exhausted();
    }

    #[test]
    fn terminal_connect_steps_complete_immediately() {
        let mut ready = ScriptedConnectSocket::new([Poll::Ready(Ok(()))], [ConnectStep::Ready]);
        assert!(matches!(
            poll_complete_connect_with(&mut ready, &mut Context::from_waker(Waker::noop())),
            Poll::Ready(Ok(()))
        ));
        ready.assert_exhausted();

        let mut failure = ScriptedConnectSocket::new(
            [Poll::Ready(Ok(()))],
            [ConnectStep::Fail(ConnectError::Io(io::Error::from(
                io::ErrorKind::ConnectionRefused,
            )))],
        );
        let ConnectError::Io(error) = poll_complete_connect_with(&mut failure, &mut Context::from_waker(Waker::noop()))
            .unwrap_ready()
            .unwrap_err()
        else {
            panic!("expected an I/O failure")
        };
        let failure_info = connect_attempt_failure("192.0.2.1:443".parse().unwrap(), ConnectError::Io(error));
        assert_eq!(failure_info.phase(), &AttemptPhase::Connect);
        assert_eq!(failure_info.recovery(), &RecoveryInfo::from(io::ErrorKind::ConnectionRefused));
        failure.assert_exhausted();
    }

    #[test]
    fn connect_readiness_errors_and_pending_complete_without_socket_checks() {
        let mut failure = ScriptedConnectSocket::new([Poll::Ready(Err(io::Error::from(io::ErrorKind::BrokenPipe)))], []);
        assert!(matches!(
            poll_complete_connect_with(&mut failure, &mut Context::from_waker(Waker::noop())),
            Poll::Ready(Err(ConnectError::Io(ref error))) if error.kind() == io::ErrorKind::BrokenPipe
        ));
        failure.assert_exhausted();

        let mut pending = ScriptedConnectSocket::new([Poll::Pending], []);
        assert!(poll_complete_connect_with(&mut pending, &mut Context::from_waker(Waker::noop())).is_pending());
        pending.assert_exhausted();
    }

    #[test]
    fn socket_address_collection_rejects_empty_iterators_and_collects_values() {
        let address = "192.0.2.1:443".parse().unwrap();
        let error = prepare_socket_addresses(empty()).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AddrNotAvailable);
        assert!(error.get_ref().unwrap().downcast_ref::<NoSocketAddresses>().is_some());
        let addresses = vec![address, "192.0.2.2:443".parse().unwrap()];
        let collected = prepare_socket_addresses(addresses.clone().into_iter()).unwrap();
        assert!(!format!("{collected:?}").is_empty());
        assert_eq!(collected.into_vec(), addresses);
        assert_eq!(prepare_socket_addresses([address].into_iter()).unwrap().into_vec(), vec![address]);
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
        .resolve("invalid\0host".to_owned(), 4343)
        .await
        .unwrap_err();

        assert_eq!(error.label().as_str(), "dns");
        assert_eq!(error.recovery().kind(), RecoveryKind::Never);
        assert!(error.source().unwrap().to_string().contains("'invalid\0host:4343'"));
    }

    #[test]
    fn system_resolver_reports_runtime_shutdown() {
        let runtime = Runtime::new().unwrap();
        let scheduler = runtime.scheduler().block_on(async |context| context.scheduler().clone()).unwrap();
        runtime.stop().unwrap();

        let error = block_on(SystemResolver { scheduler: &scheduler }.resolve("127.0.0.1".to_owned(), 80)).unwrap_err();

        assert_eq!(error.label().as_str(), LABEL_RUNTIME.as_str());
        assert_eq!(error.recovery().kind(), RecoveryKind::Unavailable);
    }

    #[test]
    #[should_panic(expected = "blocking DNS task panic")]
    fn blocking_join_error_resumes_panic_unwind() {
        let runtime = Runtime::new().unwrap();
        let scheduler = runtime.scheduler().block_on(async |context| context.scheduler().clone()).unwrap();
        let error = block_on(scheduler.spawn_blocking(|| panic!("blocking DNS task panic"))).unwrap_err();

        _ = blocking_join_error(error);
    }

    #[test]
    fn buffer_options_forward_both_requested_sizes() {
        let options = MioConnectorOptions::default().receive_buffer_size(8_192).send_buffer_size(16_384);
        let receive = RefCell::new(None);
        let send = RefCell::new(None);

        apply_buffer_options_with(
            &options,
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
    }

    #[test]
    fn buffer_options_stop_after_receive_error() {
        let options = MioConnectorOptions::default().receive_buffer_size(8_192).send_buffer_size(16_384);

        let receive_error = io::Error::new(io::ErrorKind::PermissionDenied, "receive option failed");
        let error = apply_buffer_options_with(
            &options,
            |size| {
                assert_eq!(size, 8_192);
                Err(receive_error)
            },
            |_| panic!("send option must not run after receive option failure"),
        )
        .unwrap_err();
        assert_eq!(error.setting(), SocketOptionSetting::ReceiveBufferSize(8_192));
        assert_eq!(
            error.source().unwrap().downcast_ref::<io::Error>().unwrap().kind(),
            io::ErrorKind::PermissionDenied
        );
    }

    #[test]
    fn buffer_options_preserve_send_error() {
        let options = MioConnectorOptions::default().receive_buffer_size(8_192).send_buffer_size(16_384);

        let send_error = io::Error::new(io::ErrorKind::InvalidInput, "send option failed");
        let error = apply_buffer_options_with(
            &options,
            |size| {
                assert_eq!(size, 8_192);
                Ok(())
            },
            |size| {
                assert_eq!(size, 16_384);
                Err(send_error)
            },
        )
        .unwrap_err();
        assert_eq!(error.setting(), SocketOptionSetting::SendBufferSize(16_384));
        assert_eq!(
            error.source().unwrap().downcast_ref::<io::Error>().unwrap().kind(),
            io::ErrorKind::InvalidInput
        );
    }

    #[test]
    fn default_options_skip_buffer_setters() {
        apply_buffer_options_with(
            &MioConnectorOptions::default(),
            |_| panic!("default options must not set the receive buffer size"),
            |_| panic!("default options must not set the send buffer size"),
        )
        .unwrap();
    }

    #[test]
    fn apply_no_delay_enables_tcp_nodelay_and_preserves_error() {
        let address = "192.0.2.1:443".parse().unwrap();
        let enabled = RefCell::new(None);
        let error = apply_no_delay_with(address, |value| {
            enabled.replace(Some(value));
            Err(io::Error::new(io::ErrorKind::Unsupported, "no-delay option failed"))
        })
        .unwrap_err();

        assert_eq!(enabled.into_inner(), Some(true));
        assert_eq!(error.phase(), &AttemptPhase::SocketOption);
        let option_error = error.source().unwrap().downcast_ref::<SocketOptionFailure>().unwrap();
        assert_eq!(option_error.setting(), SocketOptionSetting::NoDelay);
        assert_eq!(
            option_error.source().unwrap().downcast_ref::<io::Error>().unwrap().kind(),
            io::ErrorKind::Unsupported
        );
    }

    #[test]
    fn connector_options_preserve_and_clear_buffer_sizes() {
        let options = MioConnectorOptions::default().receive_buffer_size(32_768).send_buffer_size(65_536);
        assert_eq!(options.receive_buffer_size, Some(32_768));
        assert_eq!(options.send_buffer_size, Some(65_536));

        let cleared_receive = options.clone().receive_buffer_size(None);
        assert_eq!(cleared_receive.receive_buffer_size, None);
        assert_eq!(cleared_receive.send_buffer_size, Some(65_536));

        let cleared_send = options.send_buffer_size(None);
        assert_eq!(cleared_send.receive_buffer_size, Some(32_768));
        assert_eq!(cleared_send.send_buffer_size, None);

        assert_eq!(cleared_receive.send_buffer_size(None), MioConnectorOptions::default());
    }

    #[test]
    fn cleared_receive_option_leaves_receive_buffer_setter_unused() {
        let options = MioConnectorOptions::default().receive_buffer_size(None).send_buffer_size(16_384);
        let send = RefCell::new(None);

        apply_buffer_options_with(
            &options,
            |_| panic!("cleared receive option must not call its setter"),
            |size| {
                send.replace(Some(size));
                Ok(())
            },
        )
        .unwrap();

        assert_eq!(send.into_inner(), Some(16_384));
    }

    #[test]
    fn cleared_send_option_leaves_send_buffer_setter_unused() {
        let options = MioConnectorOptions::default().receive_buffer_size(8_192).send_buffer_size(None);
        let receive = RefCell::new(None);

        apply_buffer_options_with(
            &options,
            |size| {
                receive.replace(Some(size));
                Ok(())
            },
            |_| panic!("cleared send option must not call its setter"),
        )
        .unwrap();

        assert_eq!(receive.into_inner(), Some(8_192));
    }

    #[arty::test]
    #[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
    async fn detached_context_completes_with_registration_failure(context: arty::task::Context) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let io = MioContext::new(MioOptions::default());
        let options = MioConnectorOptions::default();
        let mut future = Box::pin(MioConnectFuture {
            address,
            options: &options,
            state: MioConnectState::Start(&io),
        });

        let error = future.as_mut().await.unwrap_err();
        assert_eq!(error.phase(), &AttemptPhase::Register);
        drop((listener, context));
    }

    #[test]
    #[should_panic(expected = "was polled after it returned Ready")]
    fn completed_mio_connect_future_panics_on_another_poll() {
        let options = MioConnectorOptions::default();
        let mut future = Box::pin(MioConnectFuture {
            address: "192.0.2.1:443".parse().unwrap(),
            options: &options,
            state: MioConnectState::Done,
        });

        _ = poll(future.as_mut());
    }

    #[test]
    #[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
    fn finishing_connection_reports_closed_registration() {
        let (context, driver) = manual_driver();
        let (source, _peer) = connected_mio_stream();
        let registration = context.register(source, Interest::WRITABLE).unwrap();
        driver.shutdown().unwrap();

        let error = finish_connection(registration, "192.0.2.1:443".parse().unwrap()).unwrap_err();
        assert_eq!(error.phase(), &AttemptPhase::Register);
        assert_eq!(error.recovery(), &RecoveryInfo::never());
        let io_error = error.source().unwrap().downcast_ref::<io::Error>().unwrap();
        assert_eq!(io_error.kind(), io::ErrorKind::BrokenPipe);
    }

    #[test]
    #[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
    fn source_error_after_readiness_reports_closed_registration() {
        let (context, driver) = manual_driver();
        let (source, _peer) = connected_mio_stream();
        let registration = context.register(source, Interest::WRITABLE).unwrap();
        driver.shutdown().unwrap();

        let step = ConnectSocket::check_connect(&registration);
        assert!(matches!(step, ConnectStep::Fail(ConnectError::RegistrationClosed(_))));
        let mut socket = ScriptedConnectSocket::new([Poll::Ready(Ok(()))], [step]);
        let error = poll_complete_connect_with(&mut socket, &mut Context::from_waker(Waker::noop()))
            .unwrap_ready()
            .unwrap_err();
        let address = "192.0.2.1:443".parse().unwrap();
        let failure = connect_attempt_failure(address, error);
        assert_eq!(failure.phase(), &AttemptPhase::Register);
        assert_eq!(failure.recovery(), &RecoveryInfo::never());
        let error = connect_failures(vec![failure]);
        assert_eq!(error.label().as_str(), "registration");
        assert_eq!(error.recovery(), RecoveryInfo::never());
        socket.assert_exhausted();
    }

    #[test]
    #[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
    fn connect_socket_write_readiness_reports_closed_registration() {
        let (context, driver) = manual_driver();
        let (source, _peer) = connected_mio_stream();
        let address = "192.0.2.1:443".parse().unwrap();
        let registration = context.register(source, Interest::WRITABLE).unwrap();
        let options = MioConnectorOptions::default();
        let mut future = pin!(MioConnectFuture {
            address,
            options: &options,
            state: MioConnectState::Connecting(registration),
        });

        drop(driver);
        let failure = poll(future.as_mut()).unwrap_ready().unwrap_err();
        assert_eq!(failure.phase(), &AttemptPhase::Register);
        assert_eq!(failure.recovery(), &RecoveryInfo::never());
        let error = connect_failures(vec![failure]);
        assert_eq!(error.label().as_str(), "registration");
        assert_eq!(error.recovery(), RecoveryInfo::never());
    }

    #[test]
    fn benchmark_scenarios_cover_harness_outputs() {
        for (scenario, succeeded, launches, address_count) in [
            (benchmark::Scenario::OneAddress, true, 1, 1),
            (benchmark::Scenario::TwoAddressesFirstSuccess, true, 1, 2),
            (benchmark::Scenario::DelayedSecondLaunch, true, 2, 2),
            (benchmark::Scenario::FastFailureThenSuccess, true, 2, 2),
            (benchmark::Scenario::AllFailures, false, 2, 2),
        ] {
            let output = benchmark::run(benchmark::Harness::new(scenario));
            assert!(!format!("{output:?}").is_empty());
            assert_eq!(output.succeeded(), succeeded);
            assert_eq!(output.launches(), launches);
            assert_eq!(scenario.addresses().len(), address_count);
        }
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
    fn happy_eyeballs_launches_second_address_after_stagger_delay() {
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
    fn happy_eyeballs_handles_completion_and_stagger_expiry_in_same_poll() {
        let first = ManualAttempt::new();
        let dialer = ScriptedDialer::new(vec![AttemptScript::Pending(first.future()), AttemptScript::Success("second")]);
        let control = ClockControl::new();
        let clock = control.to_clock();
        let addresses = addresses();
        let mut future = pin!(race_connections(&clock, resolved(addresses.clone()), &dialer));

        assert!(poll(future.as_mut()).is_pending());
        assert_eq!(dialer.launches(), addresses[..1]);

        first.set_ready();
        control.advance(CONNECTION_ATTEMPT_DELAY);

        assert_eq!(poll(future.as_mut()).unwrap_ready().unwrap(), "first");
        assert_eq!(
            dialer.launches(),
            addresses[..1],
            "a completed attempt must take precedence over the expired stagger timer"
        );
    }

    #[test]
    fn newly_launched_pending_attempt_is_not_repolled_in_the_same_poll() {
        let first = ManualAttempt::new();
        let second = ManualAttempt::new();
        let dialer = ScriptedDialer::new(vec![
            AttemptScript::Pending(first.future()),
            AttemptScript::Pending(second.future()),
        ]);
        let control = ClockControl::new();
        let clock = control.to_clock();
        let addresses = addresses();
        let mut future = pin!(race_connections(&clock, resolved(addresses.clone()), &dialer));

        assert!(poll(future.as_mut()).is_pending());
        control.advance(CONNECTION_ATTEMPT_DELAY);
        assert!(poll(future.as_mut()).is_pending());

        assert_eq!(dialer.launches(), addresses);
        assert_eq!(second.poll_calls(), 1);
    }

    #[test]
    fn fast_failure_respects_minimum_attempt_delay() {
        let dialer = ScriptedDialer::new(vec![
            AttemptScript::Failure(FailureStage::Connect, io::ErrorKind::ConnectionRefused),
            AttemptScript::Success("second"),
        ]);
        let control = ClockControl::new();
        let clock = control.to_clock();
        let addresses = addresses();
        let mut future = pin!(race_connections(&clock, resolved(addresses.clone()), &dialer));

        assert!(poll(future.as_mut()).is_pending());
        assert_eq!(dialer.launches(), addresses[..1]);
        control.advance(MIN_CONNECTION_ATTEMPT_DELAY.checked_sub(Duration::from_millis(1)).unwrap());
        assert!(poll(future.as_mut()).is_pending());
        assert_eq!(dialer.launches(), addresses[..1]);
        control.advance(Duration::from_millis(1));
        assert_eq!(poll(future.as_mut()).unwrap_ready().unwrap(), "second");
        assert_eq!(dialer.launches(), addresses);
    }

    #[test]
    fn partially_elapsed_stagger_arms_for_remaining_time_and_wakes_at_deadline() {
        let control = ClockControl::new();
        let clock = control.to_clock();
        let sibling = ManualAttempt::new();
        let mut attempts: Attempts<&'static str, ScriptedAttemptFuture> = Attempts::new(2);
        attempts.push((0, ScriptedAttemptFuture::Pending(sibling.future())));
        let started_at = clock.instant();
        let next_launch_deadline = launch_deadline(started_at, CONNECTION_ATTEMPT_DELAY);
        let mut delay = None;
        let mut newly_launched = None;
        let wake_counter = Arc::new(WakeCounter::default());
        let waker = Waker::from(Arc::clone(&wake_counter));
        let elapsed = Duration::from_millis(240);
        let mut future = pin!(poll_fn(|cx| poll_launch_event(
            &mut attempts,
            &mut delay,
            &mut newly_launched,
            cx,
            &clock,
            next_launch_deadline,
        )));

        control.advance(elapsed);
        assert!(poll_with(future.as_mut(), &waker).is_pending());
        control.advance(Duration::from_millis(9));
        assert_eq!(wake_counter.count(), 0);
        control.advance(Duration::from_millis(1));
        assert_eq!(wake_counter.count(), 1);
        assert_eq!(clock.instant().saturating_duration_since(started_at), CONNECTION_ATTEMPT_DELAY);

        assert!(matches!(poll_with(future.as_mut(), &waker), Poll::Ready(LaunchEvent::LaunchNext)));
    }

    #[test]
    fn unarmed_floor_timer_launches_immediately_after_its_deadline() {
        let control = ClockControl::new();
        let clock = control.to_clock();
        let sibling = ManualAttempt::new();
        let mut attempts: Attempts<&'static str, ScriptedAttemptFuture> = Attempts::new(2);
        attempts.push((0, ScriptedAttemptFuture::Pending(sibling.future())));
        let next_launch_deadline = launch_deadline(clock.instant(), MIN_CONNECTION_ATTEMPT_DELAY);
        let mut delay = None;
        let mut newly_launched = None;

        control.advance(MIN_CONNECTION_ATTEMPT_DELAY);
        let event = poll_launch_event(
            &mut attempts,
            &mut delay,
            &mut newly_launched,
            &mut Context::from_waker(Waker::noop()),
            &clock,
            next_launch_deadline,
        );

        assert!(matches!(event, Poll::Ready(LaunchEvent::LaunchNext)));
        assert!(delay.is_none());
    }

    #[test]
    fn asynchronous_fast_failure_waits_only_for_remaining_launch_floor() {
        let dialer = ScriptedDialer::new(vec![
            AttemptScript::FailureAfterPolls(1, FailureStage::Connect, io::ErrorKind::ConnectionRefused),
            AttemptScript::Success("second"),
        ]);
        let control = ClockControl::new();
        let clock = control.to_clock();
        let addresses = addresses();
        let wake_counter = Arc::new(WakeCounter::default());
        let waker = Waker::from(Arc::clone(&wake_counter));
        let mut future = pin!(race_connections(&clock, resolved(addresses.clone()), &dialer));

        assert!(poll_with(future.as_mut(), &waker).is_pending());
        control.advance(Duration::from_millis(2));
        assert!(poll_with(future.as_mut(), &waker).is_pending());
        assert_eq!(dialer.launches(), addresses[..1]);

        let wakes_before_deadline = wake_counter.count();
        control.advance(Duration::from_millis(7));
        assert_eq!(wake_counter.count(), wakes_before_deadline);

        control.advance(Duration::from_millis(1));
        assert_eq!(wake_counter.count(), wakes_before_deadline.saturating_add(1));

        assert_eq!(poll_with(future.as_mut(), &waker).unwrap_ready().unwrap(), "second");
        assert_eq!(dialer.launches(), addresses);
    }

    #[test]
    fn launch_floor_starts_when_lazy_attempt_future_is_first_polled() {
        let control = Arc::new(ClockControl::new());
        let clock = control.to_clock();
        let dialer = LazyStartDialer::new(Arc::clone(&control), clock.clone());
        let addresses = addresses();
        let mut future = pin!(race_connections(&clock, resolved(addresses.clone()), &dialer));

        // Model descheduling after race construction but before its first poll.
        control.advance(Duration::from_secs(1));
        assert!(poll(future.as_mut()).is_pending());
        assert_eq!(dialer.starts().len(), 1);
        control.advance(MIN_CONNECTION_ATTEMPT_DELAY.checked_sub(Duration::from_millis(1)).unwrap());
        assert!(poll(future.as_mut()).is_pending());
        assert_eq!(dialer.starts().len(), 1);
        control.advance(Duration::from_millis(1));

        assert_eq!(poll(future.as_mut()).unwrap_ready().unwrap(), "second");
        let starts = dialer.starts();
        assert_eq!(starts[1].saturating_duration_since(starts[0]), MIN_CONNECTION_ATTEMPT_DELAY);
        assert_eq!(dialer.connected_addresses(), addresses);
    }

    #[test]
    fn fast_failure_restarts_delay_before_third_launch() {
        let first = ManualAttempt::new();
        let dialer = ScriptedDialer::new(vec![
            AttemptScript::FailureAfterPolls(1, FailureStage::Connect, io::ErrorKind::ConnectionRefused),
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
    fn immediate_failure_after_pending_attempt_waits_before_third_launch() {
        let first = ManualAttempt::new();
        let dialer = ScriptedDialer::new(vec![
            AttemptScript::Pending(first.future()),
            AttemptScript::Failure(FailureStage::Connect, io::ErrorKind::ConnectionRefused),
            AttemptScript::Success("third"),
        ]);
        let control = ClockControl::new();
        let clock = control.to_clock();
        let addresses = three_addresses();
        let mut future = pin!(race_connections(&clock, resolved(addresses.clone()), &dialer));

        assert!(poll(future.as_mut()).is_pending());
        control.advance(CONNECTION_ATTEMPT_DELAY);
        assert!(poll(future.as_mut()).is_pending());
        assert_eq!(dialer.launches(), addresses[..2]);

        control.advance(MIN_CONNECTION_ATTEMPT_DELAY.checked_sub(Duration::from_millis(1)).unwrap());
        assert!(poll(future.as_mut()).is_pending());
        assert_eq!(dialer.launches(), addresses[..2]);
        control.advance(Duration::from_millis(1));

        assert_eq!(poll(future.as_mut()).unwrap_ready().unwrap(), "third");
        assert_eq!(dialer.launches(), addresses);
    }

    #[test]
    fn asynchronous_failures_preserve_all_attempts_in_address_order() {
        let dialer = ScriptedDialer::new(vec![
            AttemptScript::FailureAfterPolls(2, FailureStage::Connect, io::ErrorKind::TimedOut),
            AttemptScript::FailureAfterPolls(1, FailureStage::SocketOption, io::ErrorKind::BrokenPipe),
            AttemptScript::Failure(FailureStage::Connect, io::ErrorKind::ConnectionRefused),
        ]);
        let control = ClockControl::new();
        let clock = control.to_clock();
        let addresses = three_addresses();
        let mut future = pin!(race_connections(&clock, resolved(addresses.clone()), &dialer));

        assert!(poll(future.as_mut()).is_pending());
        control.advance(CONNECTION_ATTEMPT_DELAY);
        assert!(poll(future.as_mut()).is_pending());
        assert_eq!(dialer.launches(), addresses[..2]);
        control.advance(MIN_CONNECTION_ATTEMPT_DELAY);

        let error = poll(future.as_mut()).unwrap_ready().unwrap_err();
        let aggregate = error.source().unwrap().downcast_ref::<ConnectFailures>().unwrap();
        let failures = aggregate.failures();

        assert_eq!(dialer.launches(), addresses);
        assert_eq!(failures.len(), 3);
        assert_eq!(
            failures[0].source().unwrap().downcast_ref::<io::Error>().unwrap().kind(),
            io::ErrorKind::TimedOut
        );
        assert_eq!(failures[1].phase(), &AttemptPhase::SocketOption);
        assert_eq!(
            failures[2].source().unwrap().downcast_ref::<io::Error>().unwrap().kind(),
            io::ErrorKind::ConnectionRefused
        );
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
        control.advance(CONNECTION_ATTEMPT_DELAY);
        assert!(poll_with(future.as_mut(), &waker).is_pending());
        let wakes_after_final_launch = wake_counter.count();

        control.advance(CONNECTION_ATTEMPT_DELAY);
        assert_eq!(
            wake_counter.count(),
            wakes_after_final_launch,
            "the final launch must not arm another delay"
        );
    }

    #[test]
    fn final_drain_returns_a_pending_attempt_that_succeeds() {
        let first = ManualAttempt::new();
        let second = ManualAttempt::new();
        let dialer = ScriptedDialer::new(vec![
            AttemptScript::Pending(first.future()),
            AttemptScript::Pending(second.future()),
        ]);
        let control = ClockControl::new();
        let clock = control.to_clock();
        let mut future = pin!(race_connections(&clock, resolved(addresses()), &dialer));

        assert!(poll(future.as_mut()).is_pending());
        control.advance(CONNECTION_ATTEMPT_DELAY);
        assert!(poll(future.as_mut()).is_pending());

        first.set_ready();
        assert_eq!(poll(future.as_mut()).unwrap_ready().unwrap(), "first");
        assert_eq!(first.dropped(), 1);
        assert_eq!(second.dropped(), 1);
    }

    #[test]
    fn final_failure_launch_drops_armed_stagger_timer() {
        let second = ManualAttempt::new();
        let dialer = ScriptedDialer::new(vec![
            AttemptScript::FailureAfterPolls(1, FailureStage::Connect, io::ErrorKind::ConnectionRefused),
            AttemptScript::Pending(second.future()),
        ]);
        let control = ClockControl::new();
        let clock = control.to_clock();
        let wake_counter = Arc::new(WakeCounter::default());
        let waker = Waker::from(Arc::clone(&wake_counter));
        let mut future = pin!(race_connections(&clock, resolved(addresses()), &dialer));

        assert!(poll_with(future.as_mut(), &waker).is_pending());
        control.advance(MIN_CONNECTION_ATTEMPT_DELAY);
        assert!(poll_with(future.as_mut(), &waker).is_pending());
        assert_eq!(dialer.launches(), addresses());
        let wakes_after_final_launch = wake_counter.count();

        control.advance(CONNECTION_ATTEMPT_DELAY);
        assert_eq!(
            wake_counter.count(),
            wakes_after_final_launch,
            "the final launch must unregister the armed stagger delay"
        );
    }

    #[test]
    fn all_address_failures_select_highest_recoverability_after_reversed_completion() {
        let dialer = ScriptedDialer::new(vec![
            AttemptScript::FailureAfterPolls(2, FailureStage::SocketOption, io::ErrorKind::BrokenPipe),
            AttemptScript::Failure(FailureStage::Connect, io::ErrorKind::NetworkUnreachable),
        ]);
        let control = ClockControl::new();
        let clock = control.to_clock();
        let mut future = pin!(race_connections(&clock, resolved(addresses()), &dialer));

        assert!(poll(future.as_mut()).is_pending());
        control.advance(CONNECTION_ATTEMPT_DELAY);
        let error = poll(future.as_mut()).unwrap_ready().unwrap_err();

        assert_eq!(error.label().as_str(), "socket_option");
        assert_eq!(error.recovery().kind(), RecoveryKind::Retry);
        let aggregate = error.source().unwrap().downcast_ref::<ConnectFailures>().unwrap();
        let representative = aggregate.source().unwrap().downcast_ref::<AttemptFailure>().unwrap();
        assert_eq!(representative.phase(), &AttemptPhase::SocketOption);
        assert_eq!(
            representative
                .source()
                .unwrap()
                .downcast_ref::<SocketOptionFailure>()
                .unwrap()
                .source()
                .unwrap()
                .downcast_ref::<io::Error>()
                .unwrap()
                .kind(),
            io::ErrorKind::BrokenPipe
        );
    }

    #[test]
    fn immediate_launch_loop_failures_preserve_attempt_order() {
        let dialer = ScriptedDialer::new(vec![
            AttemptScript::Failure(FailureStage::SocketOption, io::ErrorKind::BrokenPipe),
            AttemptScript::Failure(FailureStage::Connect, io::ErrorKind::ConnectionRefused),
        ]);
        let control = ClockControl::new();
        let clock = control.to_clock();
        let mut future = pin!(race_connections(&clock, resolved(addresses()), &dialer));

        assert!(poll(future.as_mut()).is_pending());
        control.advance(MIN_CONNECTION_ATTEMPT_DELAY);
        let error = poll(future.as_mut()).unwrap_ready().unwrap_err();
        let aggregate = error.source().unwrap().downcast_ref::<ConnectFailures>().unwrap();
        let failures = aggregate.failures();

        assert_eq!(failures.len(), 2);
        // The aggregate must retain the launch-loop failure, not only the
        // terminal attempt consumed after the loop finishes.
        assert_eq!(failures[0].phase(), &AttemptPhase::SocketOption);
        assert_eq!(
            failures[0]
                .source()
                .unwrap()
                .downcast_ref::<SocketOptionFailure>()
                .unwrap()
                .source()
                .unwrap()
                .downcast_ref::<io::Error>()
                .unwrap()
                .kind(),
            io::ErrorKind::BrokenPipe
        );
        assert_eq!(failures[1].phase(), &AttemptPhase::Connect);
        assert_eq!(
            failures[1].source().unwrap().downcast_ref::<io::Error>().unwrap().kind(),
            io::ErrorKind::ConnectionRefused
        );
    }

    #[test]
    fn single_address_failure_preserves_attempt_error_and_public_wrapper() {
        let address = addresses()[0];
        let dialer = ScriptedDialer::new(vec![AttemptScript::Failure(FailureStage::SocketOption, io::ErrorKind::BrokenPipe)]);

        let error = race_connections(&ClockControl::new().to_clock(), resolved(vec![address]), &dialer)
            .unwrap_ready()
            .unwrap_err();

        assert_eq!(error.label().as_str(), "socket_option");
        assert_eq!(error.recovery().kind(), RecoveryKind::Retry);
        let failure = error.source().unwrap().source().unwrap().downcast_ref::<AttemptFailure>().unwrap();
        assert_eq!(failure.phase(), &AttemptPhase::SocketOption);
        assert_eq!(
            failure
                .source()
                .unwrap()
                .downcast_ref::<SocketOptionFailure>()
                .unwrap()
                .source()
                .unwrap()
                .downcast_ref::<io::Error>()
                .unwrap()
                .kind(),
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
        // Real loopback sockets are an accepted exception to the no-real-socket
        // unit-test policy: the closed-registration tests shut down the driver
        // before exercising the registration and perform no connector TCP I/O.
        let listener = TcpListener::bind("127.0.0.1:0").or_else(|_| TcpListener::bind("[::1]:0")).unwrap();
        let peer = StdTcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (stream, _) = listener.accept().unwrap();
        stream.set_nonblocking(true).unwrap();
        (TcpStream::from_std(stream), peer)
    }

    fn poll<F: Future>(future: Pin<&mut F>) -> Poll<F::Output> {
        poll_with(future, Waker::noop())
    }

    fn poll_with<F: Future>(future: Pin<&mut F>, waker: &Waker) -> Poll<F::Output> {
        future.poll(&mut Context::from_waker(waker))
    }

    /// Counts wakes in connection-loop tests.
    ///
    /// Tests read this count only after `ClockControl::advance` delivers ready
    /// wakers synchronously. The counter publishes no associated state, so its
    /// relaxed ordering is limited to this count-only sequencing assumption.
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

    /// Extracts values from scripted polls.
    trait PollReadyExt<T> {
        /// Fails the test if the poll remains pending.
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

    /// Supplies scripted readiness and connection state.
    struct ScriptedConnectSocket {
        /// Results consumed in readiness order.
        readiness: RefCell<VecDeque<Poll<io::Result<()>>>>,
        /// Results consumed after readiness succeeds.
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
        fn poll_write_ready(&mut self, _context: &mut Context<'_>) -> Poll<StdResult<(), ConnectError>> {
            self.readiness
                .borrow_mut()
                .pop_front()
                .unwrap()
                .map(|result| result.map_err(ConnectError::Io))
        }

        fn check_connect(&self) -> ConnectStep {
            self.steps.borrow_mut().pop_front().unwrap()
        }
    }

    /// Produces scripted DNS results and records requests.
    #[derive(Clone)]
    struct ScriptedResolver {
        /// One-shot resolver result.
        result: Arc<Mutex<Option<Result<ResolvedAddresses>>>>,
        /// Resolver requests observed by tests.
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

    /// Selects the typed construction path for a scripted failure.
    #[derive(Clone, Copy)]
    enum FailureStage {
        /// Fails while opening or completing the TCP connection.
        Connect,
        /// Fails while applying a socket option.
        SocketOption,
    }

    /// Selects one scripted connection result.
    enum AttemptScript {
        /// Produces a future that stays pending.
        Pending(ManualAttemptFuture),
        /// Produces a stream value.
        Success(&'static str),
        /// Produces an error from a selected typed construction path.
        Failure(FailureStage, io::ErrorKind),
        /// Produces an error after pending polls.
        FailureAfterPolls(usize, FailureStage, io::ErrorKind),
    }

    /// Delivers scripts and records launched addresses.
    #[derive(Clone)]
    struct ScriptedDialer {
        /// Remaining scripts.
        scripts: Arc<Mutex<VecDeque<AttemptScript>>>,
        /// Addresses observed by tests.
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
                AttemptScript::Failure(stage, kind) => ScriptedAttemptFuture::Ready(Some(Err(scripted_failure(address, stage, kind)))),
                AttemptScript::FailureAfterPolls(pending_polls, stage, kind) => ScriptedAttemptFuture::FailureAfterPolls {
                    pending_polls,
                    failure: Some(Err(scripted_failure(address, stage, kind))),
                },
            }
        }
    }

    /// Constructs a scripted failure through its stage-specific error path.
    fn scripted_failure(address: SocketAddr, stage: FailureStage, kind: io::ErrorKind) -> AttemptFailure {
        let error = io::Error::from(kind);
        match stage {
            FailureStage::Connect => AttemptFailure::from_connect_io(address, error),
            FailureStage::SocketOption => AttemptFailure::from_socket_option(address, SocketOptionFailure::no_delay(error)),
        }
    }

    /// Stores a scripted connection future's state.
    enum ScriptedAttemptFuture {
        /// Delegates to a controlled pending future.
        Pending(ManualAttemptFuture),
        /// Holds an immediate result.
        Ready(Option<StdResult<&'static str, AttemptFailure>>),
        /// Delays a scripted failure.
        FailureAfterPolls {
            /// Polls remaining before failure.
            pending_polls: usize,
            /// Failure produced when polling completes.
            failure: Option<StdResult<&'static str, AttemptFailure>>,
        },
    }

    impl Future for ScriptedAttemptFuture {
        type Output = StdResult<&'static str, AttemptFailure>;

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

    /// Produces attempts whose starts occur when the future receives its first poll.
    struct LazyStartDialer {
        /// Advances the controlled clock between construction and the first attempt poll.
        control: Arc<ClockControl>,
        /// Supplies timestamps observed from attempt polling.
        clock: Clock,
        /// Assigns attempt numbers to each connection request.
        next: AtomicUsize,
        /// Records when each future starts.
        starts: Arc<Mutex<Vec<Instant>>>,
        /// Records addresses associated with started attempts.
        connected_addresses: Arc<Mutex<Vec<SocketAddr>>>,
    }

    impl LazyStartDialer {
        /// Creates a test connector that simulates a pause before the first attempt starts.
        fn new(control: Arc<ClockControl>, clock: Clock) -> Self {
            Self {
                control,
                clock,
                next: AtomicUsize::new(0),
                starts: Arc::default(),
                connected_addresses: Arc::default(),
            }
        }

        /// Returns a snapshot of first-poll timestamps.
        fn starts(&self) -> Vec<Instant> {
            self.starts
                .lock()
                .unwrap_or_else(|_| panic!("lazy start log lock was poisoned"))
                .clone()
        }

        /// Returns a snapshot of addresses whose attempts started.
        fn connected_addresses(&self) -> Vec<SocketAddr> {
            self.connected_addresses
                .lock()
                .unwrap_or_else(|_| panic!("lazy address log lock was poisoned"))
                .clone()
        }
    }

    impl Dialer for LazyStartDialer {
        type Stream = &'static str;
        type Future = LazyStartFuture;

        fn connect(&self, address: SocketAddr) -> Self::Future {
            // The test polls all attempts on one thread, so relaxed access
            // needs only to assign each synchronous construction a number.
            LazyStartFuture {
                address,
                index: self.next.fetch_add(1, Ordering::Relaxed),
                control: Arc::clone(&self.control),
                clock: self.clock.clone(),
                starts: Arc::clone(&self.starts),
                connected_addresses: Arc::clone(&self.connected_addresses),
            }
        }
    }

    /// Records its start on first poll and completes immediately afterward.
    struct LazyStartFuture {
        /// Address completed by this attempt.
        address: SocketAddr,
        /// Selects the scripted result.
        index: usize,
        /// Simulates time passing before the first attempt begins.
        control: Arc<ClockControl>,
        /// Supplies the start timestamp.
        clock: Clock,
        /// Receives the first-poll timestamp.
        starts: Arc<Mutex<Vec<Instant>>>,
        /// Receives the address associated with the first poll.
        connected_addresses: Arc<Mutex<Vec<SocketAddr>>>,
    }

    impl Future for LazyStartFuture {
        type Output = StdResult<&'static str, AttemptFailure>;

        fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Self::Output> {
            let this = self.get_mut();
            if this.index == 0 {
                // This gap is longer than the launch floor, exposing a launch
                // timestamp recorded before the lazy future receives a poll.
                this.control.advance(Duration::from_secs(1));
            }
            this.starts
                .lock()
                .unwrap_or_else(|_| panic!("lazy start log lock was poisoned"))
                .push(this.clock.instant());
            this.connected_addresses
                .lock()
                .unwrap_or_else(|_| panic!("lazy address log lock was poisoned"))
                .push(this.address);

            if this.index == 0 {
                Poll::Ready(Err(AttemptFailure::from_connect_io(
                    this.address,
                    io::Error::from(io::ErrorKind::ConnectionRefused),
                )))
            } else {
                Poll::Ready(Ok("second"))
            }
        }
    }

    /// Creates a controllable attempt and records destruction.
    struct ManualAttempt {
        /// Destruction count shared with the future.
        dropped: Arc<AtomicUsize>,
        /// Completion signal shared with the future.
        ready: Arc<AtomicBool>,
        /// Poll count shared with the future.
        poll_calls: Arc<AtomicUsize>,
    }

    impl ManualAttempt {
        fn new() -> Self {
            Self {
                dropped: Arc::new(AtomicUsize::new(0)),
                ready: Arc::new(AtomicBool::new(false)),
                poll_calls: Arc::new(AtomicUsize::new(0)),
            }
        }

        fn future(&self) -> ManualAttemptFuture {
            ManualAttemptFuture {
                dropped: Arc::clone(&self.dropped),
                ready: Arc::clone(&self.ready),
                poll_calls: Arc::clone(&self.poll_calls),
            }
        }

        fn set_ready(&self) {
            // The test sets and polls readiness on the same thread, so relaxed
            // access does not need to synchronize any associated state.
            self.ready.store(true, Ordering::Relaxed);
        }

        fn dropped(&self) -> usize {
            // The test observes after synchronous polling or an explicit drop.
            // That sequencing establishes destruction before this same-thread
            // relaxed load; the counter is not a cross-thread completion signal.
            self.dropped.load(Ordering::Relaxed)
        }

        /// Returns the number of polls delivered to the controlled attempt.
        fn poll_calls(&self) -> usize {
            self.poll_calls.load(Ordering::Relaxed)
        }
    }

    /// Remains pending until marked ready or dropped and records destruction.
    struct ManualAttemptFuture {
        /// Destruction count shared with the handle.
        dropped: Arc<AtomicUsize>,
        /// Signals that the attempt can return successfully.
        ready: Arc<AtomicBool>,
        /// Counts polls issued to this attempt.
        poll_calls: Arc<AtomicUsize>,
    }

    impl Future for ManualAttemptFuture {
        type Output = StdResult<&'static str, AttemptFailure>;

        fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Self::Output> {
            self.poll_calls.fetch_add(1, Ordering::Relaxed);
            // The test sets readiness synchronously before explicitly polling
            // this future, so no cross-thread ordering is required.
            if self.ready.load(Ordering::Relaxed) {
                Poll::Ready(Ok("first"))
            } else {
                Poll::Pending
            }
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
