// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Deterministic connection policy contracts.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use fetch_options::{ConnectionKeepAlive, ConnectionLifetime};

#[test]
fn fixed_lifetime_resolves_to_its_duration() {
    let fixed = ConnectionLifetime::fixed(Duration::from_secs(17));
    assert_eq!(fixed.resolve(), Some(Duration::from_secs(17)));
}

#[test]
fn generated_lifetime_resolves_once_per_connection() {
    let calls = Arc::new(AtomicUsize::new(0));
    let observed = Arc::clone(&calls);
    let generated = ConnectionLifetime::per_connection(move || {
        observed.fetch_add(1, Ordering::Relaxed);
        Some(Duration::from_secs(23))
    });
    assert_eq!(calls.load(Ordering::Relaxed), 0);
    assert_eq!(generated.resolve(), Some(Duration::from_secs(23)));
    assert_eq!(calls.load(Ordering::Relaxed), 1);
}

#[test]
fn connection_keep_alive_disables_probes() {
    assert!(matches!(ConnectionKeepAlive::disabled(), ConnectionKeepAlive::Disabled));
}
