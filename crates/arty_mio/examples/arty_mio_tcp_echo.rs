// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Runs a one-megabyte Tcp echo transfer through Arty Mio.

use std::io::{self, Read, Write};
use std::net::TcpListener;

use arty::task::Context;
use arty_mio::{MioContext, MioOptions, Registered, RegistrationClosed};
use mio::Interest;
use mio::event::Source;
use mio::net::TcpStream;

const PAYLOAD_SIZE: usize = 1024 * 1024;

/// Matches the Winsock error for a connect operation that still runs.
#[cfg(windows)]
const CONNECT_IN_PROGRESS_OS_ERROR: i32 = 10_036;

/// Matches the BSD socket error for a connect operation that still runs.
#[cfg(target_vendor = "apple")]
const CONNECT_IN_PROGRESS_OS_ERROR: i32 = 36;

/// Matches the Linux socket error for a connect operation that still runs.
#[cfg(all(unix, not(target_vendor = "apple")))]
const CONNECT_IN_PROGRESS_OS_ERROR: i32 = 115;

#[arty::main(workers = 1)]
async fn main(cx: Context) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("the loopback address must be available");
    let address = listener.local_addr().expect("the listener must have a local address");
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("the client must connect to the echo server");
        let mut buffer = vec![0; PAYLOAD_SIZE];
        stream.read_exact(&mut buffer).expect("the client must send the full payload");
        stream.write_all(&buffer).expect("the echo server must write the full payload");
    });

    let io = cx.io().context::<MioContext>(&MioOptions::default());
    let stream = connect(address).expect("the nonblocking connection must start");
    let mut registration = io
        .register(stream, Interest::READABLE | Interest::WRITABLE)
        .expect("Mio must register the connected stream");
    wait_connected(&mut registration)
        .await
        .expect("the nonblocking connection must complete");

    let payload: Vec<_> = (0_u8..=u8::MAX).cycle().take(PAYLOAD_SIZE).collect();
    write_all(&mut registration, &payload)
        .await
        .expect("the client must send the full payload");
    let mut received = vec![0; payload.len()];
    read_exact(&mut registration, &mut received)
        .await
        .expect("the client must receive the full echo");
    assert_eq!(received, payload);

    drop(registration);
    server.join().expect("the echo server must finish cleanly");
    println!("echoed {PAYLOAD_SIZE} bytes through Arty Mio");
}

fn connect(address: std::net::SocketAddr) -> io::Result<TcpStream> {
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
