// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Connection keep-alive configuration.

use std::time::Duration;

use crate::{DEFAULT_KEEP_ALIVE_INTERVAL, DEFAULT_KEEP_ALIVE_TIMEOUT};

/// Controls how HTTP connections are kept alive between requests.
///
/// Keep-alive sends probes that can help keep open connections available for reuse.
/// Probes apply to HTTP/2 and to HTTP/3 when the transport supports it.
/// HTTP/1.1 connections do not get probes.
///
/// Use [`disabled`](Self::disabled), [`active_connections`](Self::active_connections),
/// or [`active_and_idle_connections`](Self::active_and_idle_connections). The two
/// probe constructors use 20 seconds for each argument that is `None`. You can also
/// build the variants directly.
#[derive(Debug, Default, Clone)]
pub enum ConnectionKeepAlive {
    /// Keep-alive is disabled.
    ///
    /// The server can close these connections. The client discards a closed connection
    /// when it tries to use it again.
    #[default]
    Disabled,
    /// Send keep-alive probes only on connections that are actively handling requests.
    ///
    /// Idle connections are allowed to close naturally.
    ActiveConnections {
        /// How frequently keep-alive probes are sent.
        interval: Duration,
        /// Maximum time to wait for a probe response before closing the connection.
        timeout: Duration,
    },
    /// Send keep-alive probes on all connections, including idle pooled connections.
    ActiveAndIdleConnections {
        /// How frequently keep-alive probes are sent.
        interval: Duration,
        /// Maximum time to wait for a probe response before closing the connection.
        timeout: Duration,
    },
}

impl ConnectionKeepAlive {
    /// Disables keep-alive. Equivalent to [`ConnectionKeepAlive::Disabled`].
    #[must_use]
    // #[gamma::skip(fn_value.default, tag = "equivalent", reason = "the derived Default implementation selects the same Disabled variant")]
    pub fn disabled() -> Self {
        Self::Disabled
    }

    /// Creates a configuration that sends probes only on active connections.
    ///
    /// Idle connections can close. `interval` sets the time between probes.
    /// `timeout` sets how long to wait for a response before closing the connection.
    /// Each value defaults to 20 seconds when it is `None`. Some transports ignore
    /// `timeout` or treat both probe modes in the same way.
    #[must_use]
    pub fn active_connections(interval: impl Into<Option<Duration>>, timeout: impl Into<Option<Duration>>) -> Self {
        Self::ActiveConnections {
            interval: interval.into().unwrap_or(DEFAULT_KEEP_ALIVE_INTERVAL),
            timeout: timeout.into().unwrap_or(DEFAULT_KEEP_ALIVE_TIMEOUT),
        }
    }

    /// Creates a configuration that sends probes on active and idle connections.
    ///
    /// `interval` sets the time between probes. `timeout` sets how long to wait for
    /// a response before closing the connection. Each value defaults to 20 seconds
    /// when it is `None`. Some transports ignore `timeout` or treat both probe modes
    /// in the same way.
    #[must_use]
    pub fn active_and_idle_connections(interval: impl Into<Option<Duration>>, timeout: impl Into<Option<Duration>>) -> Self {
        Self::ActiveAndIdleConnections {
            interval: interval.into().unwrap_or(DEFAULT_KEEP_ALIVE_INTERVAL),
            timeout: timeout.into().unwrap_or(DEFAULT_KEEP_ALIVE_TIMEOUT),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fmt::Debug;

    use super::*;

    #[test]
    fn assert_connection_keep_alive_type() {
        static_assertions::assert_impl_all!(
            ConnectionKeepAlive: Send,
            Sync,
            Clone,
            Debug,
            Default
        );
    }

    #[test]
    fn connection_keep_alive_default() {
        assert!(matches!(ConnectionKeepAlive::default(), ConnectionKeepAlive::Disabled));
    }

    #[test]
    fn connection_keep_alive_disabled() {
        assert!(matches!(ConnectionKeepAlive::disabled(), ConnectionKeepAlive::Disabled));
    }

    #[test]
    fn connection_keep_alive_active_connections() {
        assert!(matches!(
            ConnectionKeepAlive::active_connections(Duration::from_secs(10), Duration::from_secs(15)),
            ConnectionKeepAlive::ActiveConnections { interval, timeout }
                if interval == Duration::from_secs(10) && timeout == Duration::from_secs(15)
        ));
        assert!(matches!(
            ConnectionKeepAlive::active_connections(None, None),
            ConnectionKeepAlive::ActiveConnections { interval, timeout }
                if interval == DEFAULT_KEEP_ALIVE_INTERVAL && timeout == DEFAULT_KEEP_ALIVE_TIMEOUT
        ));
        assert!(matches!(
            ConnectionKeepAlive::active_connections(Some(Duration::from_secs(5)), Some(Duration::from_secs(5))),
            ConnectionKeepAlive::ActiveConnections { interval, timeout }
                if interval == Duration::from_secs(5) && timeout == Duration::from_secs(5)
        ));
    }

    #[test]
    fn connection_keep_alive_active_and_idle_connections() {
        assert!(matches!(
            ConnectionKeepAlive::active_and_idle_connections(Duration::from_secs(10), Duration::from_secs(15)),
            ConnectionKeepAlive::ActiveAndIdleConnections { interval, timeout }
                if interval == Duration::from_secs(10) && timeout == Duration::from_secs(15)
        ));
        assert!(matches!(
            ConnectionKeepAlive::active_and_idle_connections(None, None),
            ConnectionKeepAlive::ActiveAndIdleConnections { interval, timeout }
                if interval == DEFAULT_KEEP_ALIVE_INTERVAL && timeout == DEFAULT_KEEP_ALIVE_TIMEOUT
        ));
        assert!(matches!(
            ConnectionKeepAlive::active_and_idle_connections(Some(Duration::from_secs(5)), Some(Duration::from_secs(5))),
            ConnectionKeepAlive::ActiveAndIdleConnections { interval, timeout }
                if interval == Duration::from_secs(5) && timeout == Duration::from_secs(5)
        ));
    }
}
