// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Demonstrates a TCP echo transfer through `arty_mio`.
//!
//! The example registers a nonblocking
//! [`TcpStream`](https://docs.rs/mio/latest/mio/net/struct.TcpStream.html) with read and write interest. It uses
//! source borrows and readiness waits to connect, write, and read through a
//! direct try-then-wait loop.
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
use arty_mio::{MioContext, MioOptions, Registered};
use mio::Interest;
use mio::event::Source;
use mio::net::TcpStream;

/// Uses a payload large enough to exercise repeated readiness waits.
const PAYLOAD_SIZE: usize = 1024 * 1024;

/// Identifies the Windows pending-connect error.
#[cfg(windows)]
const CONNECT_IN_PROGRESS_OS_ERROR: i32 = 10_036;

/// Identifies the Unix pending-connect error.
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

    let io = cx.io().context::<MioContext>(|| Ok(MioOptions::default()))?;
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

/// Starts a nonblocking TCP connection and retries interrupted attempts.
fn connect(address: SocketAddr) -> io::Result<TcpStream> {
    loop {
        match TcpStream::connect(address) {
            Ok(stream) => return Ok(stream),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
}

/// Writes all bytes through a direct try-then-wait loop.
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

/// Reads the requested byte count through a direct try-then-wait loop.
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

/// Waits for read readiness.
fn wait_read_ready<S>(registration: &mut Registered<S>) -> impl Future<Output = io::Result<()>> + Send + use<'_, S>
where
    S: Source + Send + 'static,
{
    let ready = registration.read_ready();
    async move { ready.await.map_err(registration_closed) }
}

/// Waits for write readiness.
fn wait_write_ready<S>(registration: &mut Registered<S>) -> impl Future<Output = io::Result<()>> + Send + use<'_, S>
where
    S: Source + Send + 'static,
{
    let ready = registration.write_ready();
    async move { ready.await.map_err(registration_closed) }
}

/// Waits for a nonblocking TCP connect and checks the final socket state.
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

/// Reports whether a peer-address lookup still represents a pending connect.
fn connect_is_pending(error: &io::Error) -> bool {
    matches!(error.kind(), io::ErrorKind::NotConnected | io::ErrorKind::WouldBlock)
        || error.raw_os_error() == Some(CONNECT_IN_PROGRESS_OS_ERROR)
}

/// Converts registration and readiness errors into an I/O error for the example.
fn registration_closed<E>(error: E) -> io::Error
where
    E: std::error::Error + Send + Sync + 'static,
{
    io::Error::new(io::ErrorKind::BrokenPipe, error)
}
