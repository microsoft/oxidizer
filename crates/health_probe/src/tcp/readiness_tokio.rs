// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Tokio integration for TCP readiness.
//!
//! The server listens only while the aggregate state is [`Health::Healthy`].
//! It closes each accepted connection without reading or writing data. Use a
//! dedicated readiness address so health changes do not affect application traffic.
//!
//! The caller must use a continuously driven Tokio runtime with networking enabled.
//! The caller must also drive the supplied clock continuously. Health changes are
//! asynchronous, so the socket can briefly show the previous state during a transition.
//! Cancel the future during shutdown to release the address.

use std::io;
use std::net::SocketAddr;
use std::time::Duration;

use health::{Health, Monitor};
use tick::Clock;
use tokio::net::{TcpListener, TcpStream};

/// Delay before retrying a listener-level accept failure.
///
/// The delay prevents resource-exhaustion errors from causing a tight loop. A short
/// delay keeps the readiness outage visible while allowing the process to recover.
const ACCEPT_RETRY_DELAY: Duration = Duration::from_millis(100);

trait TcpIo {
    type Listener: Sync;
    type Stream: Send;

    fn bind(&self, address: SocketAddr) -> impl Future<Output = io::Result<Self::Listener>> + Send;
    fn accept<'a>(&'a self, listener: &'a Self::Listener) -> impl Future<Output = io::Result<Self::Stream>> + Send + 'a;
}

trait HealthMonitor {
    fn health(&self) -> Health;
    fn changed(&mut self) -> impl Future<Output = ()> + Send;
}

enum ListenerEvent<S> {
    HealthChanged,
    Accepted(io::Result<S>),
}

#[expect(clippy::use_self, reason = "qualified calls avoid recursive trait dispatch")]
impl HealthMonitor for Monitor {
    fn health(&self) -> Health {
        Monitor::health(self)
    }

    // #[gamma::skip(fn_value.unit, tag = "timeout", reason = "Removing the monitor wait makes the unhealthy server loop non-yielding, so no asynchronous test timeout can observe it.")]
    async fn changed(&mut self) {
        Monitor::changed(self).await;
    }
}

struct TokioTcp;

fn is_peer_accept_error(error: &io::Error) -> bool {
    let standard_kind = matches!(
        error.kind(),
        io::ErrorKind::ConnectionAborted | io::ErrorKind::ConnectionRefused | io::ErrorKind::ConnectionReset
    );

    #[cfg(target_os = "linux")]
    {
        standard_kind
            || matches!(
                error.raw_os_error(),
                Some(
                    libc::ENETDOWN
                        | libc::EPROTO
                        | libc::ENOPROTOOPT
                        | libc::EHOSTDOWN
                        | libc::ENONET
                        | libc::EHOSTUNREACH
                        | libc::EOPNOTSUPP
                        | libc::ENETUNREACH
                )
            )
    }

    #[cfg(not(target_os = "linux"))]
    standard_kind
}

impl TcpIo for TokioTcp {
    type Listener = TcpListener;
    type Stream = TcpStream;

    #[cfg_attr(coverage_nightly, coverage(off))] // Native socket I/O is outside deterministic test policy.
    async fn bind(&self, address: SocketAddr) -> io::Result<Self::Listener> {
        TcpListener::bind(address).await
    }

    #[cfg_attr(coverage_nightly, coverage(off))] // Native socket I/O is outside deterministic test policy.
    async fn accept(&self, listener: &Self::Listener) -> io::Result<Self::Stream> {
        listener.accept().await.map(|(stream, _)| stream)
    }
}

/// Builds a Tokio TCP readiness server.
///
/// Supply the required monitor, address, and clock with [`Builder::new`]. Then call
/// [`Builder::serve`] to run the server.
///
/// # Examples
///
/// ```no_run
/// # #[cfg(feature = "tcp-readiness-tokio")]
/// # async fn example(monitor: health::Monitor, clock: tick::Clock) -> std::io::Result<()> {
/// use health_probe::tcp::readiness_tokio::Builder;
///
/// let address = "0.0.0.0:8081".parse().unwrap();
/// Builder::new(monitor, address, clock).serve().await
/// # }
/// ```
#[derive(Debug)]
pub struct Builder {
    monitor: Monitor,
    address: SocketAddr,
    clock: Clock,
}

impl Builder {
    /// Creates a TCP readiness server builder.
    #[must_use]
    // #[gamma::skip(fn_value.default, tag = "unviable", reason = "The required monitor, address, and clock have no valid default server configuration.")]
    pub fn new(monitor: Monitor, address: SocketAddr, clock: Clock) -> Self {
        Self { monitor, address, clock }
    }

    /// Serves TCP readiness on the configured address.
    ///
    /// The server binds the address only while the aggregate state is [`Health::Healthy`].
    /// It closes accepted connections and continues to listen. When the state becomes
    /// degraded or unhealthy, it drops the listener until the process recovers. It also
    /// keeps listening after a peer-specific accept failure. A listener-level failure
    /// drops and reopens the listener.
    ///
    /// Cancel this future to stop the server and release the address.
    ///
    /// # Errors
    ///
    /// Returns an error when the server cannot bind the address before it has listened
    /// successfully. Later bind failures are retried while the process remains healthy.
    /// The future runs until cancellation and does not return successfully.
    #[cfg_attr(coverage_nightly, coverage(off))] // Thin native-I/O entry point delegates to covered policy logic.
    // #[gamma::skip(fn_value.ok, tag = "native-adapter", reason = "This thin Tokio socket entry point cannot be executed without prohibited host network I/O; deterministic tests cover the delegated readiness policy through scripted I/O.")]
    pub async fn serve(self) -> io::Result<()> {
        self.serve_with_io(TokioTcp).await
    }

    async fn serve_with_io<I: TcpIo + Send + Sync>(mut self, io: I) -> io::Result<()> {
        serve_with(io, &mut self.monitor, self.address, &self.clock).await
    }
}

async fn serve_with<I: TcpIo + Send + Sync, M: HealthMonitor + Send>(
    io: I,
    monitor: &mut M,
    address: SocketAddr,
    clock: &Clock,
) -> io::Result<()> {
    let mut bound_once = false;

    'server: loop {
        while monitor.health() != Health::Healthy {
            monitor.changed().await;
        }

        let listener = loop {
            // #[gamma::skip(cond.always_true, cond.negate, relational.ne_to_eq, tag = "timeout", reason = "These mutations turn the healthy bind loop into non-yielding repetition before another future can be polled.")]
            if monitor.health() != Health::Healthy {
                // #[gamma::skip(loop.break_value_default, tag = "equivalent", reason = "Option's default value is None for every listener type.")]
                break None;
            }
            match io.bind(address).await {
                Ok(listener) => {
                    bound_once = true;
                    break Some(listener);
                }
                Err(error) if !bound_once => return Err(error),
                Err(_) => {
                    wait_before_retry(monitor, clock).await;
                }
            }
        };
        let Some(listener) = listener else {
            continue 'server;
        };
        if monitor.health() != Health::Healthy {
            continue;
        }

        let mut accept_first = false;
        let retry = loop {
            match next_listener_event(&io, &listener, monitor, accept_first).await {
                ListenerEvent::HealthChanged => {
                    accept_first = true;
                    if monitor.health() != Health::Healthy {
                        // #[gamma::skip(loop.break_value_default, tag = "equivalent", reason = "The default bool is false, which is the required no-retry result.")]
                        break false;
                    }
                }
                ListenerEvent::Accepted(accepted) => {
                    // #[gamma::skip(assign_value.default, tag = "equivalent", reason = "The default bool is false, which restores health-first priority.")]
                    accept_first = false;
                    match accepted {
                        Ok(stream) => drop(stream),
                        Err(error) if is_peer_accept_error(&error) => {}
                        Err(_) => break true,
                    }
                }
            }
        };
        drop(listener);

        if retry {
            wait_before_retry(monitor, clock).await;
        }
    }
}

async fn next_listener_event<I: TcpIo + Sync, M: HealthMonitor + Send>(
    io: &I,
    listener: &I::Listener,
    monitor: &mut M,
    accept_first: bool,
) -> ListenerEvent<I::Stream> {
    if accept_first {
        tokio::select! {
            biased;
            accepted = io.accept(listener) => ListenerEvent::Accepted(accepted),
            () = monitor.changed() => ListenerEvent::HealthChanged,
        }
    } else {
        tokio::select! {
            biased;
            () = monitor.changed() => ListenerEvent::HealthChanged,
            accepted = io.accept(listener) => ListenerEvent::Accepted(accepted),
        }
    }
}

async fn wait_before_retry(monitor: &mut (impl HealthMonitor + Send), clock: &Clock) {
    let delay = clock.delay(ACCEPT_RETRY_DELAY);
    tokio::pin!(delay);

    // #[gamma::skip(literal.bool_flip, tag = "equivalent", reason = "When the initial health notification and delay are both ready, either branch returns before another bind attempt.")]
    let mut delay_first = false;
    loop {
        // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "Always preferring the delay differs only in whether the first ready health notification is consumed before returning.")]
        if delay_first {
            tokio::select! {
                biased;
                () = &mut delay => return,
                () = monitor.changed() => {}
            }
        } else {
            tokio::select! {
                biased;
                () = monitor.changed() => {}
                () = &mut delay => return,
            }
        }
        if monitor.health() != Health::Healthy {
            return;
        }
        delay_first = true;
    }
}

#[cfg(test)]
mod tests;
