// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Runs a one-megabyte TCP echo transfer through Arty Mio.

use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::thread::Builder;

use arty::task::Context;
use arty_mio::{MioContext, MioOptions, Registered, RegistrationClosed};
use mio::Interest;
use mio::event::Source;
use mio::net::TcpStream;

const PAYLOAD_SIZE: usize = 1024 * 1024;

/// Matches the Winsock error for a connect operation that still runs.
#[cfg(windows)]
const CONNECT_IN_PROGRESS_OS_ERROR: i32 = 10_036;

/// Matches the target's socket error for a connect operation that still runs.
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

fn connect(address: SocketAddr) -> io::Result<TcpStream> {
    loop {
        match TcpStream::connect(address) {
            Ok(stream) => return Ok(stream),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
}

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

async fn wait_read_ready<S>(registration: &Registered<S>) -> io::Result<()>
where
    S: Source + Send + Sync + 'static,
{
    std::future::poll_fn(|context| registration.poll_read_ready(context))
        .await
        .map_err(registration_closed)
}

async fn wait_write_ready<S>(registration: &Registered<S>) -> io::Result<()>
where
    S: Source + Send + Sync + 'static,
{
    std::future::poll_fn(|context| registration.poll_write_ready(context))
        .await
        .map_err(registration_closed)
}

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

fn connect_is_pending(error: &io::Error) -> bool {
    matches!(error.kind(), io::ErrorKind::NotConnected | io::ErrorKind::WouldBlock)
        || error.raw_os_error() == Some(CONNECT_IN_PROGRESS_OS_ERROR)
}

fn registration_closed(error: RegistrationClosed) -> io::Error {
    io::Error::new(io::ErrorKind::BrokenPipe, error)
}
