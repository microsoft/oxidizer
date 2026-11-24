// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Integration between the public Arty context path and Mio readiness.

#![allow(clippy::unwrap_used, reason = "test code")]

testing_aids::init_tracing!();

use std::io::{self, Read as _, Write as _};
use std::net::{SocketAddr, TcpStream as StdTcpStream, UdpSocket as StdUdpSocket};

use arty::task::Context;
use arty_mio::{MioContext, MioOptions, Registered, RegistrationClosed};
use mio::Interest;
use mio::event::Source;
use mio::net::{TcpListener, TcpStream, UdpSocket};

// Short datagram values keep the UDP exchange independent of buffer limits.
const UDP_REQUEST: &[u8] = b"request-over-udp";
const UDP_RESPONSE: &[u8] = b"response-over-udp";
// The value is small enough for loopback buffers and large enough for the
// 128-byte read buffer to require many progress steps.
const TCP_TRANSFER_SIZE: usize = 16 * 1024;

#[arty::test]
async fn udp_endpoint_exchanges_datagrams_through_arty(context: Context) {
    let io = context.io().context::<MioContext>(&MioOptions::default());
    let receiver = UdpSocket::bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let peer = StdUdpSocket::bind("127.0.0.1:0").unwrap();
    peer.connect(receiver.local_addr().unwrap()).unwrap();
    let mut registration = io.register(receiver, Interest::READABLE | Interest::WRITABLE).unwrap();

    peer.send(UDP_REQUEST).unwrap();
    wait_read_ready(&registration).await.unwrap();

    let mut buffer = [0; 64];
    let (length, address) = registration.source_mut().unwrap().recv_from(&mut buffer).unwrap();
    assert_eq!(&buffer[..length], UDP_REQUEST);
    assert_eq!(
        registration.source_mut().unwrap().recv_from(&mut buffer).unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );

    send_datagram(&mut registration, UDP_RESPONSE, address).await.unwrap();
    let length = peer.recv(&mut buffer).unwrap();
    assert_eq!(&buffer[..length], UDP_RESPONSE);
}

#[arty::test]
async fn tcp_listener_accepts_and_transfers_stream_data(context: Context) {
    let io = context.io().context::<MioContext>(&MioOptions::default());
    let listener = TcpListener::bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let address = listener.local_addr().unwrap();
    let mut listener = io.register(listener, Interest::READABLE).unwrap();

    let mut client = StdTcpStream::connect(address).unwrap();

    let request = std::iter::repeat_n(0xA5, TCP_TRANSFER_SIZE).collect::<Vec<_>>();
    let response = std::iter::repeat_n(0x5A, TCP_TRANSFER_SIZE).collect::<Vec<_>>();
    client.write_all(&request).unwrap();
    client.shutdown(std::net::Shutdown::Write).unwrap();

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

#[expect(
    clippy::future_not_send,
    reason = "registered endpoints stay worker-local and the Arty test future does not move between threads"
)]
async fn wait_read_ready<S>(registration: &Registered<S>) -> io::Result<()>
where
    S: Source + Send + 'static,
{
    std::future::poll_fn(|context| registration.poll_read_ready(context))
        .await
        .map_err(registration_closed)
}

#[expect(
    clippy::future_not_send,
    reason = "registered endpoints stay worker-local and the Arty test future does not move between threads"
)]
async fn wait_write_ready<S>(registration: &Registered<S>) -> io::Result<()>
where
    S: Source + Send + 'static,
{
    std::future::poll_fn(|context| registration.poll_write_ready(context))
        .await
        .map_err(registration_closed)
}

fn registration_closed(error: RegistrationClosed) -> io::Error {
    io::Error::new(io::ErrorKind::BrokenPipe, error)
}
