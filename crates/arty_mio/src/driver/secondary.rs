// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::collections::VecDeque;
use std::io;
use std::panic::resume_unwind;
use std::sync::Arc as StdArc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread::{self, JoinHandle};

use mio::event::Event;
use mio::{Events, Poll, Registry};
use performables::arc::Arc;
use performables::sync::condition::Condvar;
use performables::sync::mutex::{Mutex, MutexGuard};

use super::poll_wake::PollWake;
use super::{COMPLETION_BUDGET, EVENT_CAPACITY, SHUTDOWN_LIMIT};
use crate::error::{
    DriverShutdownError, SecondaryCreationError, SecondaryCreationStopped, SecondaryDriverClosed, SecondaryShutdownTimeout,
    SecondaryThreadStoppedDuringCreation, WorkerFailure,
};
use crate::registration::RegistrationEntry;
use crate::worker::{DRIVER_WAKE_TOKEN, WorkerState};

/// Runs Mio polling on a helper thread and dispatches readiness on the Arty worker.
pub(super) struct SecondaryDriver {
    /// State shared with the helper thread.
    pub(super) shared: Arc<SecondaryShared>,
    /// Completion channel used to join the helper thread during shutdown.
    finished: Receiver<()>,
    /// Helper thread that owns the blocking Mio poll loop.
    thread: JoinHandle<()>,
    /// Reused events drained from shared state during one worker cycle.
    events: Vec<Event>,
    /// Reused token-to-registration resolution output for event dispatch.
    resolved: Vec<Option<Arc<RegistrationEntry>>>,
}

impl SecondaryDriver {
    pub(super) fn new() -> Result<(Self, StdArc<PollWake>, Registry), SecondaryCreationError> {
        let shared = Arc::new(SecondaryShared::default());
        let thread_shared = Arc::clone(&shared);
        let (started_tx, started_rx) = mpsc::sync_channel(1);
        let (finished_tx, finished) = mpsc::channel();
        let thread = thread::Builder::new().name("arty-mio-secondary".to_owned()).spawn(move || {
            let created = (|| -> io::Result<_> {
                let poll = Poll::new()?;
                let poll_waker = StdArc::new(PollWake::new(poll.registry())?);
                let registry = poll.registry().try_clone()?;
                Ok((poll, poll_waker, registry))
            })();
            let (mut poll, poll_waker, registry) = match created {
                Ok(created) => created,
                Err(error) => {
                    let error = SecondaryCreationError::from(error);
                    thread_shared.record_creation_failure(error.clone());
                    let _ = started_tx.send(Err(error));
                    let _ = finished_tx.send(());
                    return;
                }
            };
            if started_tx.send(Ok((StdArc::clone(&poll_waker), registry))).is_err() {
                thread_shared.record_creation_failure(SecondaryCreationError::from(SecondaryCreationStopped::new()));
                let _ = finished_tx.send(());
                return;
            }

            let mut events = Events::with_capacity(EVENT_CAPACITY);
            let result = (|| -> Result<(), WorkerFailure> {
                loop {
                    thread_shared.worker()?;
                    if thread_shared.shutdown_requested() {
                        break;
                    }

                    match poll.poll(&mut events, None) {
                        Ok(()) => {}
                        Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                        Err(error) => return Err(error.into()),
                    }

                    let mut state = thread_shared.state();
                    state
                        .events
                        .extend(events.iter().filter(|event| event.token() != DRIVER_WAKE_TOKEN).cloned());
                    let has_events = !state.events.is_empty();
                    state.paused = has_events;
                    drop(state);
                    if has_events {
                        thread_shared.worker()?.wake_owner();
                        thread_shared.wait_until_resumed();
                    }
                }
                Ok(())
            })();
            if let Err(error) = result {
                if let Some(worker) = thread_shared.try_worker() {
                    if worker.record_failure(error) {
                        worker.wake_owner();
                    }
                } else {
                    thread_shared.record_creation_failure(SecondaryThreadStoppedDuringCreation::new().into());
                }
            }
            let _ = finished_tx.send(());
        })?;

        let (poll_waker, registry) = receive_started(&shared, &started_rx)?;
        Ok((
            Self {
                shared,
                finished,
                thread,
                events: Vec::with_capacity(COMPLETION_BUDGET),
                resolved: Vec::with_capacity(COMPLETION_BUDGET),
            },
            poll_waker,
            registry,
        ))
    }

    pub(super) fn attach(&self, worker: Arc<WorkerState>) {
        self.shared.set_worker(worker);
    }

    pub(super) fn execute_cycle(&mut self, worker: &WorkerState) -> Result<(), WorkerFailure> {
        let (resume, has_events) = drain_secondary_events(&self.shared, &mut self.events);
        if resume {
            self.shared.ready.notify_one();
        }
        if let Some(error) = worker.take_failure() {
            return Err(error);
        }
        worker.dispatch_batch(&self.events, &mut self.resolved);
        if has_events {
            worker.wake_owner();
        }
        Ok(())
    }

    /// Requests helper termination and interrupts a blocked native poll.
    pub(super) fn request_shutdown(&self, poll_waker: &PollWake) {
        self.shared.set_shutdown();
        poll_waker.wake_poll();
    }

    pub(super) fn shutdown(self, poll_waker: &PollWake, worker: &WorkerState) -> Result<(), DriverShutdownError> {
        self.request_shutdown(poll_waker);
        let result: Result<(), DriverShutdownError> = match self.finished.recv_timeout(SHUTDOWN_LIMIT) {
            Ok(()) | Err(RecvTimeoutError::Disconnected) => {
                if let Err(payload) = self.thread.join() {
                    resume_unwind(payload);
                }
                Ok(())
            }
            Err(RecvTimeoutError::Timeout) => Err(SecondaryShutdownTimeout::new().into()),
        };
        if let Some(error) = worker.take_failure() {
            return Err(error.into());
        }
        result
    }
}

/// Startup channel result shared by the helper and its worker driver.
type StartedResult = Result<(StdArc<PollWake>, Registry), SecondaryCreationError>;

/// Receives the helper startup result while retaining the first creation cause.
pub(super) fn receive_started(
    shared: &SecondaryShared,
    started_rx: &Receiver<StartedResult>,
) -> Result<(StdArc<PollWake>, Registry), SecondaryCreationError> {
    match started_rx.recv() {
        Ok(Ok(started)) => Ok(started),
        Ok(Err(error)) => Err(error),
        Err(_) => Err(shared
            .take_creation_failure()
            .unwrap_or_else(|| SecondaryThreadStoppedDuringCreation::new().into())),
    }
}

pub(super) fn drain_secondary_events(shared: &SecondaryShared, events: &mut Vec<Event>) -> (bool, bool) {
    events.clear();
    let mut state = shared.state();
    let count = COMPLETION_BUDGET.min(state.events.len());
    events.extend(state.events.drain(..count));
    let has_events = !state.events.is_empty();
    let resume = !has_events;
    if resume {
        state.paused = false;
    }
    (resume, has_events)
}

#[derive(Default)]
/// Synchronizes the secondary helper thread with its owning Arty worker.
pub(super) struct SecondaryShared {
    /// Mutable helper state protected independently from endpoint state.
    inner: Mutex<SecondaryState>,
    /// Coordinates helper startup, event backpressure, and shutdown.
    ready: Condvar,
}

impl SecondaryShared {
    pub(super) fn state(&self) -> MutexGuard<'_, SecondaryState> {
        self.inner.lock()
    }

    fn set_worker(&self, worker: Arc<WorkerState>) {
        let displaced = {
            let mut state = self.state();
            let displaced = state.worker.replace(worker);
            self.ready.notify_all();
            displaced
        };
        assert!(
            displaced.is_none(),
            "secondary driver attachment happens exactly once during construction"
        );
        drop(displaced);
    }

    /// Retains the first helper failure that happens before startup completes.
    pub(super) fn record_creation_failure(&self, error: SecondaryCreationError) {
        let mut state = self.state();
        if state.creation_failure.is_none() {
            state.creation_failure = Some(error);
        }
    }

    fn take_creation_failure(&self) -> Option<SecondaryCreationError> {
        self.state().creation_failure.take()
    }

    fn worker(&self) -> Result<Arc<WorkerState>, SecondaryDriverClosed> {
        let mut state = self.state();
        while state.worker.is_none() && !state.shutdown {
            state = self.ready.wait(state);
        }
        state.worker.clone().ok_or_else(SecondaryDriverClosed::new)
    }

    fn try_worker(&self) -> Option<Arc<WorkerState>> {
        self.state().worker.clone()
    }

    fn wait_until_resumed(&self) {
        let mut state = self.state();
        while state.paused && !state.shutdown {
            state = self.ready.wait(state);
        }
    }

    #[cfg(test)]
    pub(super) fn fail(&self, error: io::Error) {
        let worker = self.try_worker().expect("the test attaches a worker before recording a failure");
        if worker.record_failure(error) {
            worker.wake_owner();
        }
    }

    fn set_shutdown(&self) {
        let mut state = self.state();
        state.shutdown = true;
        self.ready.notify_all();
    }

    fn shutdown_requested(&self) -> bool {
        self.state().shutdown
    }
}

/// Mutable state exchanged between a secondary driver and its helper thread.
pub(super) struct SecondaryState {
    /// Worker state attached after driver construction.
    worker: Option<Arc<WorkerState>>,
    /// Events waiting for the Arty worker to dispatch.
    pub(super) events: VecDeque<Event>,
    /// First helper startup failure used when the channel closes without a result.
    creation_failure: Option<SecondaryCreationError>,
    /// Prevents more polling until the worker drains queued events.
    pub(super) paused: bool,
    /// Requests helper-thread shutdown.
    shutdown: bool,
}

impl Default for SecondaryState {
    fn default() -> Self {
        Self {
            worker: None,
            events: VecDeque::with_capacity(EVENT_CAPACITY),
            creation_failure: None,
            paused: false,
            shutdown: false,
        }
    }
}
