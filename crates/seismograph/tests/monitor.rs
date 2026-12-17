// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Public native monitor handshake, capture, and shutdown behavior.

#![cfg(feature = "test-util")]
#![cfg_attr(coverage_nightly, feature(coverage_attribute))]
#![cfg_attr(coverage_nightly, coverage(off))]

use std::io::{self, Read as _, Write as _};
use std::time::{Duration, Instant};

use seismograph::monitor::Monitor;
#[cfg(unix)]
use seismograph_protocol::discovery::Directory;
use seismograph_protocol::message::{Request, Response, SnapshotOptions};
#[cfg(unix)]
use seismograph_protocol::monitor::MonitorDescriptor;
use seismograph_protocol::monitor::MonitorOwner;
use seismograph_protocol::transport::Connection;
use seismograph_protocol::{read_response, write_request};

#[test]
#[cfg_attr(
    miri,
    ignore = "native filesystem registry discovery and local IPC require kernel resources; native and cargo careful retain monitor transport coverage"
)]
fn native_startup_publishes_a_discoverable_monitor_in_a_supplied_root() {
    #[cfg(unix)]
    let temporary = {
        use std::os::unix::fs::PermissionsExt as _;

        let permissions = std::fs::Permissions::from_mode(0o700);
        // /tmp leaves enough pathname headroom for Unix sockets. Reapplying the
        // mode normalizes mode bits filtered by the process umask.
        let directory = tempfile::Builder::new()
            .permissions(permissions.clone())
            .tempdir_in("/tmp")
            .unwrap();
        std::fs::set_permissions(directory.path(), permissions).unwrap();
        directory
    };
    #[cfg(windows)]
    let temporary = tempfile::tempdir().unwrap();
    let io = seismograph_protocol::io::MonitorIo::new_native_in(temporary.path().to_owned());
    let monitor = Monitor::builder().io(io.clone()).name("scoped-native").start().unwrap();
    let descriptor = monitor.descriptor().clone();
    let mut own_directory = None;
    for directory in seismograph_protocol::discovery::directories(&io).unwrap() {
        let directory = match directory {
            Ok(directory) => directory,
            Err(error) => {
                eprintln!("ignoring unrelated registry: {error}");
                continue;
            }
        };
        let found = match directory.descriptors() {
            Ok(mut entries) => entries.any(|entry| entry.as_ref().is_ok_and(|entry| *entry == descriptor)),
            Err(error) => {
                eprintln!("ignoring unavailable registry {}: {error}", directory.path().display());
                continue;
            }
        };
        if found {
            own_directory = Some(directory);
            break;
        }
    }
    let directory = own_directory.unwrap();
    let descriptor_path = directory.path().join(descriptor.file_name());
    let mut connection = Connection::connect(&io, &descriptor, Duration::from_secs(1)).unwrap();
    connection.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    write_request(&mut connection, 1, &Request::Hello).unwrap();
    assert!(matches!(read_response(&mut connection).unwrap(), (1, Response::Hello { .. })));
    drop(directory);
    let path = descriptor.endpoint.path().to_owned();
    drop(monitor);
    assert!(!descriptor_path.exists());
    #[cfg(unix)]
    assert!(!path.exists());
    #[cfg(windows)]
    assert!(!path.as_os_str().is_empty());
    drop(temporary);
}

#[test]
#[cfg_attr(
    miri,
    ignore = "native endpoint publication and local IPC require kernel filesystem and pipe/socket resources; native and cargo careful retain monitor transport coverage"
)]
fn monitor_publishes_a_native_endpoint_and_returns_unchanged_snapshot_data() {
    let monitor = Monitor::builder().isolated().name("worker").instance("one").start().unwrap();
    let descriptor = monitor.descriptor();
    assert_eq!(descriptor.owner, MonitorOwner::current().unwrap());
    let path = descriptor.endpoint.path();
    #[cfg(unix)]
    let directory = path.parent().unwrap().to_owned();
    #[cfg(windows)]
    assert!(path.to_str().unwrap().starts_with(r"\\.\pipe\seismograph-"));
    #[cfg(unix)]
    {
        let entries = Directory::open(&seismograph_protocol::io::MonitorIo::new_native(), &directory, &descriptor.owner).unwrap();
        let descriptors = entries.descriptors().unwrap().collect::<Result<Vec<_>, _>>().unwrap();
        assert_eq!(descriptors.as_slice(), std::slice::from_ref(descriptor));
        assert_eq!(
            MonitorDescriptor::read_file(
                &seismograph_protocol::io::MonitorIo::new_native(),
                directory.join(descriptor.file_name())
            )
            .unwrap(),
            *descriptor
        );
    }
    let mut connection = Connection::connect(
        &seismograph_protocol::io::MonitorIo::new_native(),
        descriptor,
        Duration::from_secs(1),
    )
    .unwrap();
    connection.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    write_request(&mut connection, 1, &Request::Hello).unwrap();
    assert!(
        matches!(read_response(&mut connection).unwrap(), (1, Response::Hello { instance_id, .. }) if instance_id == descriptor.instance_id)
    );
    write_request(&mut connection, 2, &Request::CaptureSnapshot(SnapshotOptions::default())).unwrap();
    let (request_id, response) = read_response(&mut connection).unwrap();
    assert_eq!(request_id, 2);
    let Response::Snapshot(bytes) = response else {
        panic!("capture must return a snapshot")
    };
    seismograph::snapshot::decode(&bytes).unwrap();
    #[cfg(unix)]
    let endpoint = descriptor.endpoint.clone();
    drop(monitor);
    assert_closed(&mut connection);
    #[cfg(unix)]
    {
        assert!(!endpoint.path().exists());
        assert!(!directory.exists());
    }
}

#[test]
#[cfg_attr(
    miri,
    ignore = "the stalled native handshake requires kernel socket or pipe cancellation; native and cargo careful retain monitor shutdown coverage"
)]
fn dropping_a_monitor_cancels_a_client_stalled_mid_handshake() {
    let monitor = Monitor::builder().isolated().name("worker").start().unwrap();
    let mut connection = Connection::connect(
        &seismograph_protocol::io::MonitorIo::new_native(),
        monitor.descriptor(),
        Duration::from_secs(1),
    )
    .unwrap();
    connection.write_all(b"SGMP").unwrap();
    let deadline = (!testing::watchdogs_disabled()).then(|| Instant::now() + testing::TEST_TIMEOUT);
    let server = loop {
        if let Some(server) = monitor.client_connections().unwrap().pop()
            && seismograph_protocol::testing::bytes_read(&server) == 4
            && seismograph_protocol::testing::read_is_pending(&server).unwrap()
        {
            break server;
        }
        if let Some(deadline) = deadline {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for the pending native read after 4 bytes"
            );
        }
        std::thread::yield_now();
    };
    assert_eq!(seismograph_protocol::testing::close_calls(&server), 0);
    let (completed, completion) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        drop(monitor);
        completed.send(()).unwrap();
    });
    testing::recv_with_watchdog(&completion).unwrap();
    worker.join().unwrap();
    assert_eq!(seismograph_protocol::testing::close_calls(&server), 1);
    connection.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
    assert_closed(&mut connection);
    drop(server);
}

fn assert_closed(connection: &mut Connection) {
    match connection.read(&mut [0]) {
        Ok(count) => assert_eq!(count, 0),
        Err(error) => assert!(matches!(
            error.kind(),
            io::ErrorKind::BrokenPipe | io::ErrorKind::ConnectionReset | io::ErrorKind::ConnectionAborted | io::ErrorKind::NotConnected
        )),
    }
}
