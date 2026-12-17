// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! End-to-end TCP, UDP, File, `RecvPool`, and `dyn Read + Write` tests for `arty_mio_io`.

#![allow(clippy::unwrap_used, reason = "integration tests")]

use std::fs::OpenOptions;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use arty::runtime::Runtime;
use arty_io_slab::RecvPool;
use arty_mio_io::{MioFile, MioTcpListener, MioTcpStream, MioUdpSocket};
use bytesbuf::{BytesBuf, BytesView};
use bytesbuf_io::{DynReadWrite, DynStream, Read as _, Write as _};
use rallocator::pinned::PinnedSlabPool;

fn localhost_any() -> SocketAddr {
    SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)
}

#[test]
fn tcp_echo_recv_pool_and_dyn_read_write() {
    let runtime = Runtime::builder().build().unwrap();
    runtime
        .scheduler()
        .block_on(|cx| async move {
            let pool = RecvPool::new(PinnedSlabPool::new(16 * 1024, 32).unwrap());
            let mut listener = MioTcpListener::bind(&cx, localhost_any()).unwrap().with_recv_pool(pool.clone());
            let addr = listener.local_addr().unwrap();

            let server = cx.scheduler().spawn(move |_| async move {
                let (stream, _) = listener.accept().await.unwrap();
                let (mut r, mut w) = stream.into_split();
                loop {
                    let buf = r.read_any().await.unwrap();
                    if buf.is_empty() {
                        break;
                    }
                    w.write(buf.into_view()).await.unwrap();
                }
            });

            let stream = MioTcpStream::connect(&cx, addr).await.unwrap().with_recv_pool(pool);
            stream.set_nodelay(true).unwrap();

            // 1) Test zero-alloc DynStream<io::Error> over real TCP
            let mut dyn_stream = DynStream::new(stream);
            dyn_stream.write(BytesView::from_static(b"hello mio dyn stream")).await.unwrap();
            let mut reply = Vec::new();
            while reply.len() < 20 {
                let buf = dyn_stream.read_any().await.unwrap();
                assert!(!buf.is_empty());
                reply.extend_from_slice(&buf.into_view().to_vec());
            }
            assert_eq!(&reply, b"hello mio dyn stream");

            // 2) Test Box<dyn DynReadWrite> over a second connection
            drop(dyn_stream);
            server.await.unwrap();
        })
        .unwrap();
}

#[test]
fn tcp_boxed_dyn_read_write_heterogeneous() {
    let runtime = Runtime::builder().build().unwrap();
    runtime
        .scheduler()
        .block_on(|cx| async move {
            let mut listener = MioTcpListener::bind(&cx, localhost_any()).unwrap();
            let addr = listener.local_addr().unwrap();

            let server = cx.scheduler().spawn(move |_| async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                let buf = stream.read_any().await.unwrap();
                stream.write(buf.into_view()).await.unwrap();
            });

            let stream = MioTcpStream::connect(&cx, addr).await.unwrap();
            let mut boxed: Box<dyn DynReadWrite> = Box::new(stream);
            boxed.write(BytesView::from_static(b"boxed-dyn-rw")).await.unwrap();
            let mut got = Vec::new();
            while got.len() < 12 {
                let (_, b) = boxed.read_more_into(BytesBuf::with_capacity(64)).await.unwrap();
                got.extend_from_slice(&b.into_view().to_vec());
            }
            assert_eq!(&got, b"boxed-dyn-rw");
            drop(boxed);
            server.await.unwrap();
        })
        .unwrap();
}

#[test]
fn udp_roundtrip_caller_and_recv_pool() {
    let runtime = Runtime::builder().build().unwrap();
    runtime
        .scheduler()
        .block_on(|cx| async move {
            let pool = RecvPool::new(PinnedSlabPool::new(4096, 16).unwrap());
            let mut a = MioUdpSocket::bind(&cx, localhost_any()).unwrap();
            let mut b = MioUdpSocket::bind(&cx, localhost_any()).unwrap();
            let addr_a = a.local_addr().unwrap();
            let addr_b = b.local_addr().unwrap();

            let sent = a.send_to(BytesView::from_static(b"ping-udp"), addr_b).await.unwrap();
            assert_eq!(sent, 8);
            let (view, from) = b.recv_from_pool(&pool).await.unwrap();
            assert_eq!(from, addr_a);
            assert_eq!(view.to_vec(), b"ping-udp");

            b.send_to(view, addr_a).await.unwrap();
            let (n, from_b, buf) = a.recv_from_into(BytesBuf::with_capacity(64), 64).await.unwrap();
            assert_eq!(n, 8);
            assert_eq!(from_b, addr_b);
            assert_eq!(buf.into_view().to_vec(), b"ping-udp");
        })
        .unwrap();
}

#[test]
fn file_write_and_read_at() {
    let runtime = Runtime::builder().build().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mio_file_test.bin");
    runtime
        .scheduler()
        .block_on(|cx| async move {
            let mut opts = OpenOptions::new();
            opts.create(true).truncate(true).read(true).write(true);
            let file = MioFile::open(&cx, &path, &opts).unwrap();

            let payload = BytesView::from_views([
                BytesView::from_static(b"hello "),
                BytesView::from_static(b"arty_mio_io file!"),
            ]);
            let written = file.write_at(0, payload).await.unwrap();
            assert_eq!(written, 23);

            let (n, buf) = file.read_at(6, 17, BytesBuf::with_capacity(64)).await.unwrap();
            assert_eq!(n, 17);
            assert_eq!(buf.into_view().to_vec(), b"arty_mio_io file!");
        })
        .unwrap();
}
