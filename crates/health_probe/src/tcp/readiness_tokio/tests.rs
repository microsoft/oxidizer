// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Unit tests for TCP error and health transition races.

use std::collections::VecDeque;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::Poll;

use futures::channel::oneshot;
use health::{Aggregator, Attribute, Component, Health, Monitor, Publisher};
use observed::Sink;
use tick::{Clock, ClockControl};
use tokio::runtime::Builder;
use tokio::sync::watch;
use tokio::task::JoinHandle;

use super::{ACCEPT_RETRY_DELAY, Builder as ReadinessBuilder, HealthMonitor, TcpIo, is_peer_accept_error, serve_with, wait_before_retry};

const ADDRESS: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 8081);

macro_rules! runtime_test {
    ($name:ident, $body:block) => {
        #[test]
        fn $name() {
            testing::execute_or_terminate_process(|| {
                Builder::new_current_thread().enable_time().build().unwrap().block_on(async $body);
            });
        }
    };
}

#[derive(Clone)]
struct ScriptedIo {
    inner: Arc<ScriptedIoInner>,
}

struct ScriptedIoInner {
    binds: Mutex<VecDeque<BindStep>>,
    accepts: Mutex<VecDeque<AcceptStep>>,
    bind_calls: watch::Sender<usize>,
    accept_calls: watch::Sender<usize>,
}

enum BindStep {
    Ready,
    ReadyTracked(oneshot::Sender<()>),
    WaitReady(oneshot::Receiver<()>),
    WaitReadyTracked(oneshot::Receiver<()>, oneshot::Sender<()>),
    Error(io::ErrorKind),
}

struct ScriptedListener {
    dropped: Option<oneshot::Sender<()>>,
}

impl Drop for ScriptedListener {
    fn drop(&mut self) {
        if let Some(dropped) = self.dropped.take() {
            let _ = dropped.send(());
        }
    }
}

enum AcceptStep {
    Ready(Arc<AtomicBool>),
    ReadyObserved {
        dropped: Arc<AtomicBool>,
        changed_calls: Arc<AtomicUsize>,
        observed_changed_calls: Arc<AtomicUsize>,
    },
    Error(io::ErrorKind),
    #[cfg(target_os = "linux")]
    RawError(i32),
    Pending,
}

struct ScriptedStream {
    dropped: Arc<AtomicBool>,
}

impl Drop for ScriptedStream {
    fn drop(&mut self) {
        self.dropped.store(true, Ordering::SeqCst);
    }
}

#[derive(Clone)]
struct ScriptedMonitor {
    healthy: Arc<AtomicBool>,
    changes: Arc<Mutex<VecDeque<oneshot::Receiver<()>>>>,
    changed_calls: Arc<AtomicUsize>,
    changed_completions: Arc<AtomicUsize>,
}

impl ScriptedMonitor {
    fn healthy() -> Self {
        Self::with_changes([])
    }

    fn with_changes(changes: impl IntoIterator<Item = oneshot::Receiver<()>>) -> Self {
        Self {
            healthy: Arc::new(AtomicBool::new(true)),
            changes: Arc::new(Mutex::new(changes.into_iter().collect())),
            changed_calls: Arc::new(AtomicUsize::new(0)),
            changed_completions: Arc::new(AtomicUsize::new(0)),
        }
    }

    fn set(&self, state: Health) {
        self.healthy.store(state == Health::Healthy, Ordering::SeqCst);
    }

    fn changed_completions(&self) -> usize {
        self.changed_completions.load(Ordering::SeqCst)
    }
}

impl HealthMonitor for ScriptedMonitor {
    fn health(&self) -> Health {
        if self.healthy.load(Ordering::SeqCst) {
            Health::Healthy
        } else {
            Health::Unhealthy
        }
    }

    async fn changed(&mut self) {
        self.changed_calls.fetch_add(1, Ordering::SeqCst);
        let change = self.changes.lock().unwrap().pop_front();
        match change {
            Some(change) => {
                change.await.unwrap();
                self.changed_completions.fetch_add(1, Ordering::SeqCst);
            }
            None => std::future::pending().await,
        }
    }
}

impl ScriptedIo {
    fn new(binds: impl IntoIterator<Item = BindStep>, accepts: impl IntoIterator<Item = AcceptStep>) -> Self {
        let (bind_calls, _) = watch::channel(0);
        let (accept_calls, _) = watch::channel(0);
        Self {
            inner: Arc::new(ScriptedIoInner {
                binds: Mutex::new(binds.into_iter().collect()),
                accepts: Mutex::new(accepts.into_iter().collect()),
                bind_calls,
                accept_calls,
            }),
        }
    }

    /// Waits until bind has been attempted at least `count` times, including pending or failed calls.
    async fn wait_for_bind_calls(&self, count: usize, server: &mut JoinHandle<io::Result<()>>) {
        let mut calls = self.inner.bind_calls.subscribe();
        tokio::select! {
            result = calls.wait_for(|observed| *observed >= count) => { _ = result.unwrap(); },
            result = server => panic!("server terminated before attempting to bind {count} times: {result:?}"),
        }
    }

    /// Waits until accept has been attempted at least `count` times, including pending or failed calls.
    async fn wait_for_accept_calls(&self, count: usize, server: &mut JoinHandle<io::Result<()>>) {
        let mut calls = self.inner.accept_calls.subscribe();
        tokio::select! {
            result = calls.wait_for(|observed| *observed >= count) => { _ = result.unwrap(); },
            result = server => panic!("server terminated before attempting to accept {count} times: {result:?}"),
        }
    }
}

impl TcpIo for ScriptedIo {
    type Listener = ScriptedListener;
    type Stream = ScriptedStream;

    fn bind(&self, _address: SocketAddr) -> impl Future<Output = io::Result<Self::Listener>> + Send {
        let inner = Arc::clone(&self.inner);
        async move {
            inner.bind_calls.send_modify(|calls| *calls += 1);
            let step = inner.binds.lock().unwrap().pop_front().unwrap();
            match step {
                BindStep::Ready => Ok(ScriptedListener { dropped: None }),
                BindStep::ReadyTracked(dropped) => Ok(ScriptedListener { dropped: Some(dropped) }),
                BindStep::WaitReady(release) => {
                    release.await.unwrap();
                    Ok(ScriptedListener { dropped: None })
                }
                BindStep::WaitReadyTracked(release, dropped) => {
                    release.await.unwrap();
                    Ok(ScriptedListener { dropped: Some(dropped) })
                }
                BindStep::Error(kind) => Err(io::Error::from(kind)),
            }
        }
    }

    fn accept<'a>(&'a self, _listener: &'a Self::Listener) -> impl Future<Output = io::Result<Self::Stream>> + Send + 'a {
        let inner = Arc::clone(&self.inner);
        async move {
            inner.accept_calls.send_modify(|calls| *calls += 1);
            let step = {
                let mut accepts = inner.accepts.lock().unwrap();
                match accepts.front() {
                    Some(AcceptStep::Pending) => None,
                    Some(_) => accepts.pop_front(),
                    None => panic!("test must script every accept outcome"),
                }
            };
            match step {
                Some(AcceptStep::Ready(dropped)) => Ok(ScriptedStream { dropped }),
                Some(AcceptStep::ReadyObserved {
                    dropped,
                    changed_calls,
                    observed_changed_calls,
                }) => {
                    observed_changed_calls.store(changed_calls.load(Ordering::SeqCst), Ordering::SeqCst);
                    Ok(ScriptedStream { dropped })
                }
                Some(AcceptStep::Error(kind)) => Err(io::Error::from(kind)),
                #[cfg(target_os = "linux")]
                Some(AcceptStep::RawError(code)) => Err(io::Error::from_raw_os_error(code)),
                Some(AcceptStep::Pending) => unreachable!(),
                None => std::future::pending().await,
            }
        }
    }
}

async fn healthy_fixture() -> (Component, Monitor, Publisher) {
    let aggregator = Aggregator::new(Sink::noop());
    let component = aggregator.component("database");
    let mut monitor = aggregator.monitor();
    let publisher = component.publisher();
    while monitor.health() != Health::Healthy {
        monitor.changed().await;
    }
    (component, monitor, publisher)
}

async fn publish_and_wait(publisher: &mut Publisher, monitor: &mut Monitor, state: Health) {
    publisher.publish(state, Vec::<Attribute>::new());
    while monitor.health() != state {
        monitor.changed().await;
    }
}

fn spawn_server(io: ScriptedIo, monitor: Monitor, clock: Clock) -> JoinHandle<io::Result<()>> {
    tokio::spawn(async move {
        let mut monitor = monitor;
        serve_with(io, &mut monitor, ADDRESS, &clock).await
    })
}

runtime_test!(builder_returns_initial_bind_failure, {
    let io = ScriptedIo::new([BindStep::Error(io::ErrorKind::PermissionDenied)], std::iter::empty::<AcceptStep>());
    let (_component, monitor, _publisher) = healthy_fixture().await;

    let mut serve = std::pin::pin!(ReadinessBuilder::new(monitor, ADDRESS, Clock::new_frozen()).serve_with_io(io));
    let Poll::Ready(Err(error)) = futures::poll!(serve.as_mut()) else {
        panic!("initial bind failure must return without waiting to retry");
    };

    assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
});

#[test]
fn peer_accept_errors_exclude_listener_failures() {
    for kind in [
        io::ErrorKind::ConnectionAborted,
        io::ErrorKind::ConnectionRefused,
        io::ErrorKind::ConnectionReset,
    ] {
        assert!(is_peer_accept_error(&io::Error::from(kind)));
    }
    for kind in [io::ErrorKind::PermissionDenied, io::ErrorKind::Other] {
        assert!(!is_peer_accept_error(&io::Error::from(kind)));
    }
    #[cfg(target_os = "linux")]
    {
        assert!(is_peer_accept_error(&io::Error::from_raw_os_error(libc::ENETDOWN)));
        assert!(!is_peer_accept_error(&io::Error::from_raw_os_error(libc::EINVAL)));
    }
}

runtime_test!(keeps_listener_for_peer_errors_and_retries_listener_errors, {
    let mut accepts = vec![
        AcceptStep::Error(io::ErrorKind::ConnectionAborted),
        AcceptStep::Error(io::ErrorKind::ConnectionReset),
        AcceptStep::Error(io::ErrorKind::ConnectionRefused),
    ];
    #[cfg(target_os = "linux")]
    accepts.extend([
        AcceptStep::RawError(libc::ENETDOWN),
        AcceptStep::RawError(libc::EPROTO),
        AcceptStep::RawError(libc::ENOPROTOOPT),
        AcceptStep::RawError(libc::EHOSTDOWN),
        AcceptStep::RawError(libc::ENONET),
        AcceptStep::RawError(libc::EHOSTUNREACH),
        AcceptStep::RawError(libc::EOPNOTSUPP),
        AcceptStep::RawError(libc::ENETUNREACH),
    ]);
    accepts.extend([AcceptStep::Error(io::ErrorKind::Other), AcceptStep::Pending]);
    let expected_accept_calls = accepts.len();
    let io = ScriptedIo::new(
        [BindStep::Ready, BindStep::Error(io::ErrorKind::AddrInUse), BindStep::Ready],
        accepts,
    );
    let (_component, monitor, _publisher) = healthy_fixture().await;
    let clock = ClockControl::new().auto_advance_timers(true).to_clock();
    let mut server = spawn_server(io.clone(), monitor, clock);

    io.wait_for_bind_calls(3, &mut server).await;
    io.wait_for_accept_calls(expected_accept_calls, &mut server).await;

    server.abort();
    assert!(server.await.unwrap_err().is_cancelled());
});

runtime_test!(initial_bind_failure_is_returned, {
    let io = ScriptedIo::new([BindStep::Error(io::ErrorKind::PermissionDenied)], std::iter::empty::<AcceptStep>());
    let mut monitor = ScriptedMonitor::healthy();
    let clock = ClockControl::new().auto_advance_timers(true).to_clock();

    let mut serve = std::pin::pin!(serve_with(io.clone(), &mut monitor, ADDRESS, &clock));
    let Poll::Ready(Err(error)) = futures::poll!(serve.as_mut()) else {
        panic!("initial bind failure must return without waiting to retry");
    };

    assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    assert_eq!(*io.inner.bind_calls.borrow(), 1);
    assert_eq!(*io.inner.accept_calls.borrow(), 0);
});

runtime_test!(accepted_connection_is_closed, {
    let dropped = Arc::new(AtomicBool::new(false));
    let io = ScriptedIo::new([BindStep::Ready], [AcceptStep::Ready(Arc::clone(&dropped)), AcceptStep::Pending]);
    let (_component, monitor, _publisher) = healthy_fixture().await;
    let mut server = spawn_server(io.clone(), monitor, Clock::new_frozen());

    io.wait_for_accept_calls(2, &mut server).await;
    assert!(dropped.load(Ordering::SeqCst));
    assert_eq!(*io.inner.bind_calls.borrow(), 1);

    server.abort();
    assert!(server.await.unwrap_err().is_cancelled());
});

runtime_test!(health_change_closes_listener_and_reopens_after_recovery, {
    let (listener_dropped, wait_listener_dropped) = oneshot::channel();
    let io = ScriptedIo::new([BindStep::ReadyTracked(listener_dropped), BindStep::Ready], [AcceptStep::Pending]);
    let (_component, mut monitor, mut publisher) = healthy_fixture().await;
    let mut server = spawn_server(io.clone(), monitor.clone(), Clock::new_frozen());

    io.wait_for_accept_calls(1, &mut server).await;
    publish_and_wait(&mut publisher, &mut monitor, Health::Unhealthy).await;
    wait_listener_dropped.await.unwrap();
    publish_and_wait(&mut publisher, &mut monitor, Health::Healthy).await;
    io.wait_for_bind_calls(2, &mut server).await;
    io.wait_for_accept_calls(2, &mut server).await;

    server.abort();
    assert!(server.await.unwrap_err().is_cancelled());
});

runtime_test!(health_change_cancels_retry_wait, {
    let (_component, mut monitor, mut publisher) = healthy_fixture().await;
    let mut retry_monitor = monitor.clone();
    let clock = Clock::new_frozen();
    let mut wait = Box::pin(wait_before_retry(&mut retry_monitor, &clock));

    assert!(matches!(futures::poll!(wait.as_mut()), Poll::Pending));
    publish_and_wait(&mut publisher, &mut monitor, Health::Unhealthy).await;
    wait.await;
});

runtime_test!(healthy_report_change_keeps_retry_waiting, {
    let (healthy_change, wait_healthy) = oneshot::channel();
    let (unhealthy_change, wait_unhealthy) = oneshot::channel();
    let mut monitor = ScriptedMonitor::with_changes([wait_healthy, wait_unhealthy]);
    let monitor_control = monitor.clone();
    let clock = Clock::new_frozen();
    let mut wait = Box::pin(wait_before_retry(&mut monitor, &clock));

    assert!(matches!(futures::poll!(wait.as_mut()), Poll::Pending));
    healthy_change.send(()).unwrap();
    assert!(matches!(futures::poll!(wait.as_mut()), Poll::Pending));

    monitor_control.set(Health::Unhealthy);
    unhealthy_change.send(()).unwrap();
    assert!(matches!(futures::poll!(wait.as_mut()), Poll::Ready(())));
});

runtime_test!(ready_retry_delay_is_not_starved_by_healthy_reports, {
    let (first_release, first_change) = oneshot::channel();
    let (second_release, second_change) = oneshot::channel();
    let mut monitor = ScriptedMonitor::with_changes([first_change, second_change]);
    let control = ClockControl::new();
    let clock = control.to_clock();
    let mut wait = Box::pin(wait_before_retry(&mut monitor, &clock));

    assert!(matches!(futures::poll!(wait.as_mut()), Poll::Pending));
    first_release.send(()).unwrap();
    assert!(matches!(futures::poll!(wait.as_mut()), Poll::Pending));
    second_release.send(()).unwrap();
    control.advance(ACCEPT_RETRY_DELAY);
    assert!(matches!(futures::poll!(wait.as_mut()), Poll::Ready(())));
    drop(wait);
    assert_eq!(monitor.changed_completions(), 1);
});

runtime_test!(health_change_after_rebind_failure_stops_rebinding, {
    let io = ScriptedIo::new(
        [BindStep::Ready, BindStep::Error(io::ErrorKind::AddrInUse)],
        [AcceptStep::Error(io::ErrorKind::Other)],
    );
    let (_component, mut monitor, mut publisher) = healthy_fixture().await;
    let control = ClockControl::new();
    let clock = control.to_clock();
    let mut server_monitor = monitor.clone();
    let mut server = Box::pin(serve_with(io.clone(), &mut server_monitor, ADDRESS, &clock));

    assert!(matches!(futures::poll!(server.as_mut()), Poll::Pending));
    assert_eq!(*io.inner.accept_calls.borrow(), 1);
    control.advance(ACCEPT_RETRY_DELAY);
    assert!(matches!(futures::poll!(server.as_mut()), Poll::Pending));
    assert_eq!(*io.inner.bind_calls.borrow(), 2);
    publish_and_wait(&mut publisher, &mut monitor, Health::Unhealthy).await;
    control.advance(ACCEPT_RETRY_DELAY);
    assert!(matches!(futures::poll!(server.as_mut()), Poll::Pending));
    assert_eq!(*io.inner.bind_calls.borrow(), 2);
});

runtime_test!(health_change_after_bind_skips_listening, {
    let (release, wait) = oneshot::channel();
    let (listener_dropped, wait_listener_dropped) = oneshot::channel();
    let io = ScriptedIo::new(
        [BindStep::WaitReadyTracked(wait, listener_dropped), BindStep::Ready],
        [AcceptStep::Pending],
    );
    let (_component, mut monitor, mut publisher) = healthy_fixture().await;
    let mut server = spawn_server(io.clone(), monitor.clone(), Clock::new_frozen());

    io.wait_for_bind_calls(1, &mut server).await;
    publish_and_wait(&mut publisher, &mut monitor, Health::Unhealthy).await;
    release.send(()).unwrap();
    wait_listener_dropped.await.unwrap();
    assert_eq!(*io.inner.accept_calls.borrow(), 0);
    publish_and_wait(&mut publisher, &mut monitor, Health::Healthy).await;
    io.wait_for_bind_calls(2, &mut server).await;
    io.wait_for_accept_calls(1, &mut server).await;

    server.abort();
    assert!(server.await.unwrap_err().is_cancelled());
});

runtime_test!(post_bind_health_check_skips_accept, {
    let (release, wait) = oneshot::channel();
    let io = ScriptedIo::new([BindStep::WaitReady(wait)], [AcceptStep::Pending]);
    let mut monitor = ScriptedMonitor::healthy();
    let monitor_control = monitor.clone();
    let control = ClockControl::new();
    let clock = control.to_clock();
    let mut server = Box::pin(serve_with(io.clone(), &mut monitor, ADDRESS, &clock));

    assert!(matches!(futures::poll!(server.as_mut()), Poll::Pending));
    monitor_control.set(Health::Unhealthy);
    release.send(()).unwrap();
    assert!(matches!(futures::poll!(server.as_mut()), Poll::Pending));
    assert_eq!(*io.inner.accept_calls.borrow(), 0);
});

runtime_test!(healthy_report_change_keeps_listener, {
    let io = ScriptedIo::new([BindStep::Ready], [AcceptStep::Pending]);
    let (_component, monitor, mut publisher) = healthy_fixture().await;
    let mut server = spawn_server(io.clone(), monitor, Clock::new_frozen());

    io.wait_for_accept_calls(1, &mut server).await;
    publisher.publish(Health::Healthy, [("revision", "2")]);
    io.wait_for_accept_calls(2, &mut server).await;
    assert_eq!(*io.inner.bind_calls.borrow(), 1);

    server.abort();
    assert!(server.await.unwrap_err().is_cancelled());
});

runtime_test!(healthy_report_changes_do_not_starve_accept, {
    let mut changes = Vec::new();
    for _ in 0..3 {
        let (release, change) = oneshot::channel();
        release.send(()).unwrap();
        changes.push(change);
    }
    let mut monitor = ScriptedMonitor::with_changes(changes);
    let first_observed_changed_calls = Arc::new(AtomicUsize::new(usize::MAX));
    let second_observed_changed_calls = Arc::new(AtomicUsize::new(usize::MAX));
    let io = ScriptedIo::new(
        [BindStep::Ready],
        [
            AcceptStep::ReadyObserved {
                dropped: Arc::new(AtomicBool::new(false)),
                changed_calls: Arc::clone(&monitor.changed_calls),
                observed_changed_calls: Arc::clone(&first_observed_changed_calls),
            },
            AcceptStep::ReadyObserved {
                dropped: Arc::new(AtomicBool::new(false)),
                changed_calls: Arc::clone(&monitor.changed_calls),
                observed_changed_calls: Arc::clone(&second_observed_changed_calls),
            },
            AcceptStep::Pending,
        ],
    );
    let clock = Clock::new_frozen();
    let mut server = Box::pin(serve_with(io, &mut monitor, ADDRESS, &clock));

    assert!(matches!(futures::poll!(server.as_mut()), Poll::Pending));
    assert_eq!(first_observed_changed_calls.load(Ordering::SeqCst), 1);
    assert_eq!(second_observed_changed_calls.load(Ordering::SeqCst), 2);
});
