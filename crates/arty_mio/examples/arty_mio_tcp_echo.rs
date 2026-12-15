// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Demonstrates an end-to-end loopback TCP echo transfer through `arty_mio` on a
//! single-worker Arty runtime.
//!
//! The example obtains a `MioContext` through
//! `Context::io().context::<MioContext>(&MioOptions::default())`, registers a
//! caller-owned nonblocking [`TcpStream`](https://docs.rs/mio/latest/mio/net/struct.TcpStream.html) with read and write interest, and
//! confirms that the nonblocking connect has completed. It then uses
//! `Registered::source_mut`, `Registered::poll_read_ready`, and
//! `Registered::poll_write_ready` in direct try-then-wait I/O loops. Finally, it
//! drops the registered stream before joining the loopback echo server and
//! checking that the returned payload matches.
//!
//! Run it with:
//!
//! ```text
//! cargo run --package arty_mio --example arty_mio_tcp_echo
//! ```

use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::thread::Builder;

use arty::task::Context;
use arty_mio::{MioContext, MioOptions, Registered, RegistrationClosed};
use mio::Interest;
use mio::event::Source;
use mio::net::TcpStream;

/// Sets the total byte count sent to and echoed by the loopback server.
///
/// This size exceeds typical loopback socket buffers so the transfer exercises
/// repeated `WouldBlock` and readiness-wait cycles while still completing
/// quickly.
const PAYLOAD_SIZE: usize = 1024 * 1024;

/// Identifies the Winsock `WSAEALREADY` error that can report a pending connect.
///
/// Windows does not map this raw error to `ErrorKind::WouldBlock` or
/// `ErrorKind::NotConnected`, so `connect_is_pending` checks the code directly.
#[cfg(windows)]
const CONNECT_IN_PROGRESS_OS_ERROR: i32 = 10_036;

/// Identifies the Unix `EINPROGRESS` error that reports a pending connect.
#[cfg(unix)]
const CONNECT_IN_PROGRESS_OS_ERROR: i32 = libc::EINPROGRESS;

#[arty::main(workers = 1)]
async fn main(cx: Context) -> Result<(), ohno::AppError> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let address = listener.local_addr()?;
    let server = Builder::new().spawn(move || -> io::Result<()> {
        let (mut stream, _) = listener.accept()?;
        let mut buffer = vec![0; PAYLOAD_SIZE];
        stream.read_exact(&mut buffer)?;
        stream.write_all(&buffer)?;
        Ok(())
    })?;

    let io = cx.io().context::<MioContext>(&MioOptions::default());
    let stream = connect(address)?;
    let mut registration = io.register(stream, Interest::READABLE | Interest::WRITABLE)?;
    wait_connected(&mut registration).await?;

    let mut payload: Vec<_> = (0_u8..=u8::MAX).cycle().take(PAYLOAD_SIZE).collect();
    write_all(&mut registration, &payload).await?;
    read_exact(&mut registration, &mut payload).await?;
    let payload_mismatched = !payload.iter().copied().eq((0_u8..=u8::MAX).cycle().take(PAYLOAD_SIZE));

    drop(registration);
    match server.join() {
        Ok(result) => result?,
        Err(payload) => std::panic::resume_unwind(payload),
    }
    if payload_mismatched {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the TCP echo server returned a payload that differed from the request",
        )
        .into());
    }
    println!("echoed {PAYLOAD_SIZE} bytes through Arty Mio");
    Ok(())
}

/// Starts a nonblocking Mio TCP connection and leaves completion checks to
/// `wait_connected`.
///
/// The call retries only when an interruption cancels the initial attempt.
fn connect(address: SocketAddr) -> io::Result<TcpStream> {
    loop {
        match TcpStream::connect(address) {
            Ok(stream) => return Ok(stream),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
}

/// Demonstrates direct try-then-wait writes through a registered TCP stream.
///
/// This helper retries interrupted writes, waits for write readiness after
/// `WouldBlock`, and reports a `WriteZero` failure if the stream accepts no
/// bytes.
async fn write_all(registration: &mut Registered<TcpStream>, mut bytes: &[u8]) -> io::Result<()> {
    while !bytes.is_empty() {
        match registration.source_mut().map_err(registration_closed)?.write(bytes) {
            Ok(0) => return Err(io::Error::new(io::ErrorKind::WriteZero, "the TCP stream accepted no bytes")),
            Ok(length) => bytes = &bytes[length..],
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                wait_write_ready(registration).await?;
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

/// Demonstrates direct try-then-wait reads through a registered TCP stream.
///
/// This helper fills `destination`, waits for read readiness after
/// `WouldBlock`, retries interrupted reads, and reports `UnexpectedEof` if the
/// peer closes first.
async fn read_exact(registration: &mut Registered<TcpStream>, mut destination: &mut [u8]) -> io::Result<()> {
    while !destination.is_empty() {
        match registration.source_mut().map_err(registration_closed)?.read(destination) {
            Ok(0) => return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "the echo server closed early")),
            Ok(length) => destination = &mut destination[length..],
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                wait_read_ready(registration).await?;
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

/// Adapts `Registered::poll_read_ready` into an asynchronous wait with
/// `std::future::poll_fn`.
///
/// The helper maps a closed registration into the example's `io::Result`
/// error type.
async fn wait_read_ready<S>(registration: &Registered<S>) -> io::Result<()>
where
    S: Source + Send + Sync + 'static,
{
    std::future::poll_fn(|context| registration.poll_read_ready(context))
        .await
        .map_err(registration_closed)
}

/// Adapts `Registered::poll_write_ready` into an asynchronous wait with
/// `std::future::poll_fn`.
///
/// The helper maps a closed registration into the example's `io::Result`
/// error type.
async fn wait_write_ready<S>(registration: &Registered<S>) -> io::Result<()>
where
    S: Source + Send + Sync + 'static,
{
    std::future::poll_fn(|context| registration.poll_write_ready(context))
        .await
        .map_err(registration_closed)
}

/// Waits until a nonblocking TCP connect completes.
///
/// Write readiness only suggests progress, so this helper also checks
/// `take_error()` and verifies `peer_addr()`. It continues waiting when the
/// socket still reports a pending connect.
async fn wait_connected(registration: &mut Registered<TcpStream>) -> io::Result<()> {
    loop {
        wait_write_ready(registration).await?;

        // Writable readiness is only a progress hint: it can be spurious or signal
        // a failed connect. Surface the pending error, then require `peer_addr` to
        // confirm the connection before continuing.
        let source = registration.source_mut().map_err(registration_closed)?;
        if let Some(error) = source.take_error()? {
            return Err(error);
        }

        match source.peer_addr() {
            Ok(_) => return Ok(()),
            Err(error) if connect_is_pending(&error) => {}
            Err(error) => return Err(error),
        }
    }
}

/// Reports whether a `peer_addr()` error means that a nonblocking connect is
/// still in progress.
fn connect_is_pending(error: &io::Error) -> bool {
    matches!(error.kind(), io::ErrorKind::NotConnected | io::ErrorKind::WouldBlock)
        || error.raw_os_error() == Some(CONNECT_IN_PROGRESS_OS_ERROR)
}

/// Converts `RegistrationClosed` into a `BrokenPipe` I/O error.
///
/// This gives the I/O helpers one error type.
fn registration_closed(error: RegistrationClosed) -> io::Error {
    io::Error::new(io::ErrorKind::BrokenPipe, error)
}
