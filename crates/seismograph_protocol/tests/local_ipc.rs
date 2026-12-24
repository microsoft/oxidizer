// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Native local transport, deadlines, cancellation, and descriptor identity.

#![cfg(feature = "test-util")]
#![cfg_attr(coverage_nightly, feature(coverage_attribute))]
#![cfg_attr(coverage_nightly, coverage(off))]

use std::io::{self, Read as _, Write as _};
use std::thread;
use std::time::Duration;

use seismograph_protocol::message::{RecordingConfiguration, Request, Response};
use seismograph_protocol::monitor::MonitorDescriptor;
use seismograph_protocol::transport::{Connection, Listener};
use seismograph_protocol::{read_request, read_response, write_request, write_response};

#[test]
#[cfg_attr(
    miri,
    ignore = "native listener and connection operations require kernel pipes or sockets; native and cargo careful retain independent-handshake coverage"
)]
fn local_handshake_is_secret_free_and_connections_are_independent() {
    let listener = seismograph_protocol::testing::listener();
    let descriptor = listener.descriptor().clone();
    let worker_descriptor = descriptor.clone();
    let worker = thread::spawn(move || {
        for request_id in [1, 2] {
            let mut stream = listener.accept().unwrap();
            assert_eq!(read_request(&mut stream).unwrap(), (request_id, Request::Hello));
            write_response(
                &mut stream,
                request_id,
                &Response::Hello {
                    instance_id: worker_descriptor.instance_id,
                    recording: RecordingConfiguration::default(),
                },
            )
            .unwrap();
        }
    });
    for request_id in [1, 2] {
        let mut stream = Connection::connect(
            &seismograph_protocol::io::MonitorIo::new_native(),
            &descriptor,
            Duration::from_secs(1),
        )
        .unwrap();
        let mut hello = Vec::new();
        write_request(&mut hello, request_id, &Request::Hello).unwrap();
        assert_eq!(hello.len(), 20);
        stream.write_all(&hello).unwrap();
        assert_eq!(
            read_response(&mut stream).unwrap(),
            (
                request_id,
                Response::Hello {
                    instance_id: descriptor.instance_id,
                    recording: RecordingConfiguration::default(),
                }
            )
        );
    }
    worker.join().unwrap();
}

#[test]
#[cfg_attr(
    miri,
    ignore = "blocked native reads and close cancellation require kernel pipes or sockets; native and cargo careful retain cancellation coverage"
)]
fn cloned_connection_can_cancel_a_blocked_read() {
    let (_peer, mut server) = seismograph_protocol::testing::connected_pair();
    let cancellation = server.try_clone().unwrap();
    assert!(!seismograph_protocol::testing::read_is_pending(&cancellation).unwrap());
    let (completed, completion) = std::sync::mpsc::channel();
    let worker = thread::spawn(move || {
        completed.send(server.read(&mut [0])).unwrap();
    });
    testing::execute_or_terminate_process(|| {
        while !seismograph_protocol::testing::read_is_pending(&cancellation).unwrap() {
            if worker.is_finished() {
                return;
            }
            thread::yield_now();
        }
    });
    if worker.is_finished() {
        worker.join().unwrap();
        panic!("read worker exited before blocking on I/O");
    }
    cancellation.close().unwrap();
    match testing::recv_with_watchdog(&completion).unwrap() {
        Ok(0) => {}
        // Windows reports CancelIoEx cancellation as ERROR_OPERATION_ABORTED (995).
        #[cfg(windows)]
        Err(error) if error.raw_os_error() == Some(995) => {}
        Err(error) if !matches!(error.kind(), io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock) => {}
        result => panic!("close did not cancel the blocked read: {result:?}"),
    }
    worker.join().unwrap();
}

#[test]
#[cfg_attr(
    miri,
    ignore = "peer-close notification requires native kernel pipe or socket semantics; native and cargo careful retain clone-close coverage"
)]
fn client_close_notifies_the_peer_while_client_clones_are_alive() {
    let (client, mut server) = seismograph_protocol::testing::connected_pair();
    let mut clone = client.try_clone().unwrap();
    server.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
    client.close().unwrap();
    assert_eq!(server.read(&mut [0]).unwrap(), 0);
    assert!(matches!(
        clone.write(&[1]).unwrap_err().kind(),
        io::ErrorKind::ConnectionAborted | io::ErrorKind::BrokenPipe
    ));
}

#[test]
#[cfg_attr(
    miri,
    ignore = "idempotent close exercises native kernel connection handles; native and cargo careful retain this coverage"
)]
fn closing_a_connection_repeatedly_is_idempotent() {
    let (client, _server) = seismograph_protocol::testing::connected_pair();
    client.close().unwrap();
    client.close().unwrap();
}

#[test]
#[cfg_attr(
    miri,
    ignore = "peer disconnect and read deadlines require native kernel connection handles; native and cargo careful retain this coverage"
)]
fn peer_disconnect_does_not_prevent_configuring_read_deadlines() {
    let (client, mut server) = seismograph_protocol::testing::connected_pair();
    drop(client);
    server.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
    assert_eq!(server.peek(&mut [0]).unwrap(), 0);
    assert_eq!(server.read(&mut [0]).unwrap(), 0);
}

#[test]
#[cfg_attr(
    miri,
    ignore = "deadline and backpressure behavior depends on native kernel pipes or sockets; native and cargo careful retain bounded deadline coverage"
)]
fn read_and_write_deadlines_remain_bounded() {
    let (_peer, mut server) = seismograph_protocol::testing::connected_pair();
    let cancellation = server.try_clone().unwrap();
    server.set_read_timeout(Some(Duration::from_millis(20))).unwrap();
    server.set_write_timeout(Some(Duration::from_millis(20))).unwrap();
    let (completed, completion) = std::sync::mpsc::channel();
    let worker = thread::spawn(move || {
        let read_error = server.read(&mut [0]).unwrap_err().kind();
        let mut written = 0;
        let chunk = [0; 8_192];
        let write_error = loop {
            match server.write(&chunk) {
                Ok(0) => panic!("a nonempty native write must make progress"),
                Ok(count) => written += count,
                Err(error) => break error.kind(),
            }
        };
        completed.send((read_error, written, write_error)).unwrap();
    });
    let result = testing::recv_with_watchdog(&completion);
    if result.is_err() {
        cancellation.close().unwrap();
    }
    let (read_error, written, write_error) = result.unwrap();
    worker.join().unwrap();
    assert!(matches!(read_error, io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock));
    assert!(written > 0);
    assert!(matches!(write_error, io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock));
}

#[test]
#[cfg_attr(
    miri,
    ignore = "descriptor claim setup uses a native temporary registry, descriptor file, and ownership lookup; native and cargo careful retain endpoint and owner validation"
)]
fn descriptor_claims_cannot_change_the_endpoint_or_owner() {
    let directory = seismograph_protocol::testing::Directory::new();
    let descriptor = directory.descriptor();
    let path = directory.path().join(descriptor.file_name());
    descriptor
        .write_file(&seismograph_protocol::io::MonitorIo::new_native(), &path)
        .unwrap();
    assert_eq!(
        MonitorDescriptor::read_file(&seismograph_protocol::io::MonitorIo::new_native(), &path).unwrap(),
        descriptor
    );
    let mut different = descriptor;
    different.process_id += 1;
    assert_eq!(
        Listener::bind(&seismograph_protocol::io::MonitorIo::new_native(), &different)
            .unwrap_err()
            .kind(),
        io::ErrorKind::PermissionDenied
    );
    assert_eq!(
        Connection::connect(
            &seismograph_protocol::io::MonitorIo::new_native(),
            &different,
            Duration::from_secs(1)
        )
        .unwrap_err()
        .kind(),
        io::ErrorKind::PermissionDenied
    );
}

#[test]
#[cfg_attr(
    miri,
    ignore = "abandoned-client accept behavior depends on native kernel pipes or sockets; native and cargo careful retain listener recovery coverage"
)]
fn a_client_that_closes_immediately_does_not_kill_the_listener() {
    let listener = seismograph_protocol::testing::listener();
    let descriptor = listener.descriptor().clone();
    drop(
        Connection::connect(
            &seismograph_protocol::io::MonitorIo::new_native(),
            &descriptor,
            Duration::from_secs(1),
        )
        .unwrap(),
    );
    listener.set_nonblocking(true).unwrap();
    match listener.accept() {
        Ok(connection) => drop(connection),
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
            // Windows recycles a pipe whose client closed before accept.
        }
        Err(error) => panic!("listener lost an abandoned connection: {error}"),
    }
    let mut client = Connection::connect(
        &seismograph_protocol::io::MonitorIo::new_native(),
        &descriptor,
        Duration::from_secs(1),
    )
    .unwrap();
    listener.set_nonblocking(false).unwrap();
    let mut server = testing::execute_or_terminate_process(|| listener.accept().unwrap());
    testing::execute_or_terminate_process(|| {
        client.write_all(&[42]).unwrap();
        let mut byte = [0];
        server.read_exact(&mut byte).unwrap();
        assert_eq!(byte, [42]);
    });
}
