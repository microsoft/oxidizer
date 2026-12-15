// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Verifies real loopback UDP and TCP I/O through `arty_mio`'s public API.
//!
//! These tests exercise both
//! `Context::io().context::<MioContext>(&MioOptions::default())` and direct
//! `MioDriver::execute_cycle` usage. They verify that callers retain Mio socket
//! ownership through `Registered<S>` and use readiness hints to drive
//! nonblocking try-then-wait loops. The operating-system I/O tests stay disabled
//! under Miri because Mio depends on native readiness APIs.

#![allow(clippy::unwrap_used, reason = "test code")]

testing_aids::init_tracing!();

use std::future::poll_fn;
use std::io::{self, Read as _, Write as _};
use std::net::{Shutdown, SocketAddr, TcpStream as StdTcpStream, UdpSocket as StdUdpSocket};
use std::task::{Context as TaskContext, Poll, Waker};
use std::time::Duration;

use arty::task::Context;
use arty_io_core::{Cycle, Driver, DriverOptions, DriverRole, IoContext};
use arty_mio::{MioContext, MioOptions, Registered, RegistrationClosed};
use mio::Interest;
use mio::event::Source;
use mio::net::{TcpListener, TcpStream, UdpSocket};
use thread_aware::ThreadBuilder;
use thread_aware_core::ThreadAware;

/// Supplies a distinct request payload for bidirectional loopback UDP tests
/// without approaching datagram size limits.
const UDP_REQUEST: &[u8] = b"request-over-udp";
/// Supplies a distinct response payload for bidirectional loopback UDP tests
/// without approaching datagram size limits.
const UDP_RESPONSE: &[u8] = b"response-over-udp";
/// Bounds readiness polling so scheduling delays can succeed while regressions
/// fail instead of hanging indefinitely.
const UDP_READINESS_ATTEMPTS: usize = 64;
/// Sets a loopback stream payload that runs quickly yet requires multiple
/// progress steps through `read_to_end`'s small scratch buffer.
const TCP_TRANSFER_SIZE: usize = 16 * 1024;

/// Verifies UDP `WouldBlock`, readiness-driven receive and send, and draining
/// through an Arty-provided `MioContext`.
#[arty::test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
async fn udp_endpoint_exchanges_datagrams_through_arty(context: Context) {
    let io = context.io().context::<MioContext>(&MioOptions::default());
    let receiver = UdpSocket::bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let peer = StdUdpSocket::bind("127.0.0.1:0").unwrap();
    peer.connect(receiver.local_addr().unwrap()).unwrap();
    let mut registration = io.register(receiver, Interest::READABLE | Interest::WRITABLE).unwrap();

    let mut buffer = [0; 64];
    assert_eq!(
        registration.source_mut().unwrap().recv_from(&mut buffer).unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );

    peer.send(UDP_REQUEST).unwrap();
    let (length, address) = receive_datagram(&mut registration, &mut buffer).await.unwrap();
    assert_eq!(&buffer[..length], UDP_REQUEST);
    assert_eq!(
        registration.source_mut().unwrap().recv_from(&mut buffer).unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );

    send_datagram(&mut registration, UDP_RESPONSE, address).await.unwrap();
    let length = peer.recv(&mut buffer).unwrap();
    assert_eq!(&buffer[..length], UDP_RESPONSE);
}

/// Verifies that a direct driver cycle retains native UDP read readiness until
/// the next `poll_read_ready` observes it.
#[test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
fn udp_worker_cycle_records_readiness_before_polling() {
    let mut io = MioContext::new(MioOptions::default());
    let worker = ThreadBuilder::default().build(std::thread::current().id());
    io.relocate(None, &worker);
    let mut driver = io
        .driver(DriverOptions::new(worker, Waker::noop().clone(), DriverRole::Primary))
        .unwrap();
    let receiver = UdpSocket::bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let peer = StdUdpSocket::bind("127.0.0.1:0").unwrap();
    peer.connect(receiver.local_addr().unwrap()).unwrap();
    let registration = io.register(receiver, Interest::READABLE).unwrap();

    peer.send(UDP_REQUEST).unwrap();
    let mut polled = None;
    for _ in 0..UDP_READINESS_ATTEMPTS {
        driver.execute_cycle(&mut Cycle::new(Duration::from_millis(25))).unwrap();
        let result = registration.poll_read_ready(&mut TaskContext::from_waker(Waker::noop()));
        if result.is_ready() {
            polled = Some(result);
            break;
        }
    }
    let polled = polled.unwrap_or_else(|| {
        panic!(
            "the native UDP poller did not report readable readiness after \
             {UDP_READINESS_ATTEMPTS} attempts"
        )
    });
    assert!(matches!(polled, Poll::Ready(Ok(()))));

    drop(registration);
    driver.shutdown().unwrap();
}

/// Verifies loopback TCP acceptance and complete multi-chunk transfer through
/// registered listener and stream readiness loops.
#[arty::test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
async fn tcp_listener_accepts_and_transfers_stream_data(context: Context) {
    let io = context.io().context::<MioContext>(&MioOptions::default());
    let listener = TcpListener::bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let address = listener.local_addr().unwrap();
    let mut listener = io.register(listener, Interest::READABLE).unwrap();

    let mut client = StdTcpStream::connect(address).unwrap();

    let request = std::iter::repeat_n(0xA5, TCP_TRANSFER_SIZE).collect::<Vec<_>>();
    let response = std::iter::repeat_n(0x5A, TCP_TRANSFER_SIZE).collect::<Vec<_>>();
    client.write_all(&request).unwrap();
    client.shutdown(Shutdown::Write).unwrap();

    let (stream, _) = accept(&mut listener).await.unwrap();
    drop(listener);
    let mut stream = io.register(stream, Interest::READABLE | Interest::WRITABLE).unwrap();

    assert_eq!(read_to_end(&mut stream).await.unwrap(), request);
    write_all(&mut stream, &response).await.unwrap();
    drop(stream);

    let mut received = Vec::new();
    client.read_to_end(&mut received).unwrap();
    assert_eq!(received, response);
}

/// Accepts a registered listener connection with a direct try-then-wait loop.
///
/// The helper retries interruptions and waits for read readiness after
/// `WouldBlock`.
async fn accept(listener: &mut Registered<TcpListener>) -> io::Result<(TcpStream, SocketAddr)> {
    loop {
        let result = listener.source_mut().map_err(registration_closed)?.accept();
        match result {
            Ok(connection) => return Ok(connection),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                wait_read_ready(&*listener).await?;
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
}

/// Reads a registered TCP stream to EOF with direct try-then-wait operations.
///
/// The helper retries interruptions and awaits read readiness after
/// `WouldBlock`.
async fn read_to_end(stream: &mut Registered<TcpStream>) -> io::Result<Vec<u8>> {
    let mut result = Vec::new();
    let mut buffer = [0; 128];

    loop {
        let read = stream.source_mut().map_err(registration_closed)?.read(&mut buffer);
        match read {
            Ok(0) => return Ok(result),
            Ok(length) => result.extend_from_slice(&buffer[..length]),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                wait_read_ready(&*stream).await?;
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
}

/// Writes a complete TCP payload through direct try-then-wait operations.
///
/// The helper retries interruptions, awaits write readiness after
/// `WouldBlock`, and rejects a zero-byte write.
async fn write_all(stream: &mut Registered<TcpStream>, mut bytes: &[u8]) -> io::Result<()> {
    while !bytes.is_empty() {
        let written = stream.source_mut().map_err(registration_closed)?.write(bytes);
        match written {
            Ok(0) => return Err(io::Error::new(io::ErrorKind::WriteZero, "the TCP stream accepted no bytes")),
            Ok(length) => bytes = &bytes[length..],
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                wait_write_ready(&*stream).await?;
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

/// Sends one complete datagram through direct try-then-wait UDP I/O.
///
/// The helper retries interruptions and awaits write readiness after
/// `WouldBlock`.
async fn send_datagram(socket: &mut Registered<UdpSocket>, bytes: &[u8], address: SocketAddr) -> io::Result<()> {
    loop {
        let sent = socket.source_mut().map_err(registration_closed)?.send_to(bytes, address);
        match sent {
            Ok(length) if length == bytes.len() => return Ok(()),
            Ok(length) => {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    format!("the UDP socket sent {length} of {} bytes", bytes.len()),
                ));
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                wait_write_ready(&*socket).await?;
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
}

/// Receives one datagram through direct try-then-wait UDP I/O.
///
/// The helper retries interruptions and awaits read readiness after
/// `WouldBlock`.
async fn receive_datagram(socket: &mut Registered<UdpSocket>, buffer: &mut [u8]) -> io::Result<(usize, SocketAddr)> {
    loop {
        let received = socket.source_mut().map_err(registration_closed)?.recv_from(buffer);
        match received {
            Ok(received) => return Ok(received),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                wait_read_ready(&*socket).await?;
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
}

/// Adapts `Registered::poll_read_ready` to an asynchronous readiness wait.
async fn wait_read_ready<S>(registration: &Registered<S>) -> io::Result<()>
where
    S: Source + Send + Sync + 'static,
{
    poll_fn(|context| registration.poll_read_ready(context))
        .await
        .map_err(registration_closed)
}

/// Adapts `Registered::poll_write_ready` to an asynchronous readiness wait.
async fn wait_write_ready<S>(registration: &Registered<S>) -> io::Result<()>
where
    S: Source + Send + Sync + 'static,
{
    poll_fn(|context| registration.poll_write_ready(context))
        .await
        .map_err(registration_closed)
}

/// Maps `RegistrationClosed` to `io::ErrorKind::BrokenPipe`.
fn registration_closed(error: RegistrationClosed) -> io::Error {
    io::Error::new(io::ErrorKind::BrokenPipe, error)
}
