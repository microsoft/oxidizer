// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Shares the worker lifecycle used by the Arty loopback fixtures.

use std::io;
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use futures::channel::oneshot;
use futures::future::{Either, select};

/// Limits scripted request headers so a peer cannot grow the fixture buffer without bound.
pub(super) const MAX_REQUEST_HEADER_BYTES: usize = 64 * 1_024;

/// Owns acceptance, cancellation, and teardown for one loopback fixture exchange.
pub(super) struct LoopbackWorker {
    address: SocketAddr,
    /// Completes the event-driven accept cancellation during cleanup.
    stop_tx: Option<oneshot::Sender<()>>,
    /// Shares accepted-socket registration state with the background worker.
    state: Arc<Mutex<LoopbackState>>,
    /// Keeps the background worker until `join` or `Drop` consumes it.
    thread: Option<JoinHandle<()>>,
}

/// Coordinates accepted-socket registration with fixture cleanup.
///
/// The lock makes registration and the cleanup handoff one operation. Cleanup signals the
/// pending accept and independently shuts down any registered socket clone it takes; the lock
/// does not order socket I/O with either action.
struct LoopbackState {
    /// Prevents a worker from registering a socket after cleanup begins.
    stopped: bool,
    /// Holds a clone of the accepted socket so cleanup can interrupt protocol I/O.
    connection: Option<TcpStream>,
}

/// Clears a registered socket clone when the worker releases the accepted socket.
struct ClearConnection<'a> {
    /// Shares cleanup state with the worker and fixture.
    state: &'a Mutex<LoopbackState>,
}

impl Drop for ClearConnection<'_> {
    fn drop(&mut self) {
        if let Ok(mut state) = self.state.lock() {
            state.connection = None;
        }
    }
}

impl LoopbackWorker {
    /// Starts a one-shot worker and gives its accepted socket to `protocol`.
    pub(super) fn start(protocol: impl FnOnce(TcpStream) -> io::Result<()> + Send + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let state = Arc::new(Mutex::new(LoopbackState {
            stopped: false,
            connection: None,
        }));
        let (stop_tx, stop_rx) = oneshot::channel::<()>();
        let thread = thread::spawn({
            let state = Arc::clone(&state);
            move || serve_one(listener, stop_rx, &state, protocol)
        });

        Self {
            address,
            stop_tx: Some(stop_tx),
            state,
            thread: Some(thread),
        }
    }

    /// Returns the bound loopback endpoint for the test client.
    pub(super) fn address(&self) -> SocketAddr {
        self.address
    }

    /// Waits for the worker to finish and propagates any worker panic.
    pub(super) fn join(mut self) {
        self.thread.take().unwrap().join().unwrap();
    }
}

impl Drop for LoopbackWorker {
    fn drop(&mut self) {
        drop(self.stop_tx.take());

        let mut state = self.state.lock().unwrap();
        state.stopped = true;
        let connection = state.connection.take();
        drop(state);

        if let Some(connection) = connection {
            _ = connection.shutdown(Shutdown::Both);
        }

        if !thread::panicking()
            && let Some(thread) = self.thread.take()
        {
            thread.join().unwrap();
        }
    }
}

/// Accepts one connection, registers its clone, and runs the fixture protocol.
fn serve_one(
    listener: TcpListener,
    stop_rx: oneshot::Receiver<()>,
    state: &Mutex<LoopbackState>,
    protocol: impl FnOnce(TcpStream) -> io::Result<()>,
) {
    let accepted = {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_io().build().unwrap();
        runtime.block_on(accept_one(listener, stop_rx))
    };
    let Some((stream, _)) = accepted.unwrap() else {
        return;
    };

    // Clone before taking the state lock so socket duplication cannot poison it.
    let connection = stream.try_clone().unwrap();
    let mut state_guard = state.lock().unwrap();
    if state_guard.stopped {
        return;
    }
    state_guard.connection = Some(connection);
    let _clear_connection = ClearConnection { state };
    drop(state_guard);

    if let Err(error) = protocol(stream)
        && !state.lock().unwrap().stopped
    {
        #[expect(
            clippy::panic,
            reason = "integration test fixture should fail fast on unexpected loopback I/O errors"
        )]
        {
            panic!("loopback fixture I/O failed: {error}");
        }
    }
}

/// Accepts one connection unless the stop signal wins the cancellation race.
///
/// The accept arm can still win after cleanup starts. If it does, `LoopbackState` coordinates the
/// accepted socket with cleanup, which independently shuts down a registered clone.
async fn accept_one(listener: TcpListener, mut stop_rx: oneshot::Receiver<()>) -> io::Result<Option<(TcpStream, SocketAddr)>> {
    let listener = tokio::net::TcpListener::from_std(listener)?;

    loop {
        match select(std::pin::pin!(listener.accept()), stop_rx).await {
            Either::Left((Ok((stream, address)), _)) => {
                let stream = stream.into_std()?;
                stream.set_nonblocking(false)?;
                return Ok(Some((stream, address)));
            }
            Either::Left((Err(error), remaining_stop_rx)) if error.kind() == io::ErrorKind::Interrupted => {
                stop_rx = remaining_stop_rx;
            }
            Either::Left((Err(error), _)) => return Err(error),
            Either::Right(_) => return Ok(None),
        }
    }
}
