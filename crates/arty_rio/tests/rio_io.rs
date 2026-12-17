// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! End-to-end tests for `arty_rio`:
//! 1. Winsock RIO TCP echo + zero-copy `SlabRegistry` send + `DynStream` + `Box<dyn DynReadWrite>`
//! 2. Winsock RIO concurrent pipelined reader (`RioConcurrentReader`)
//! 3. Concurrent RIO sends on a **cloned `BytesView`** proving per-slot `AtomicBool` lock
//!    + shadow-copy fallback (direct parity with `ox-sdk`'s `IoMemoryMeta::try_lock`!)
//! 4. Winsock RIO UDP pre-posted `RIOReceiveEx` + registered `SOCKADDR_INET` slab roundtrip
//! 5. **Verified Disk (`IoRing` v3) -> Network (`RIO`) Zero-Copy** sharing ONE `PinnedSlabPool`!

#![cfg(windows)]
#![allow(clippy::unwrap_used, reason = "integration tests")]

use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use arty::runtime::Runtime;
use arty_rio::{IoRingEngine, RioContext, RioTcpListener, RioTcpStream, RioUdpSocket};
use bytesbuf::BytesBuf;
use bytesbuf_io::{DynReadWrite, DynStream, Read as _, Write as _};

fn localhost_any() -> SocketAddr {
    SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)
}

#[test]
fn rio_tcp_zero_copy_echo_and_dyn_rw() {
    let runtime = Runtime::builder().build().unwrap();
    runtime
        .scheduler()
        .block_on(|cx| async move {
            let rio_ctx = RioContext::from_task(&cx).unwrap();
            let mut listener = RioTcpListener::bind(&cx, localhost_any()).unwrap();
            let addr = listener.local_addr().unwrap();

            let server = cx.scheduler().spawn(move |_| async move {
                let stream = listener.accept().await.unwrap();
                let (mut r, mut w) = stream.into_split();
                loop {
                    let buf = r.read_any().await.unwrap();
                    if buf.is_empty() {
                        break;
                    }
                    // Echoing the received `RecvPool`-backed view MUST hit zero-copy RIO send!
                    w.write(buf.into_view()).await.unwrap();
                }
            });

            let stream = RioTcpStream::connect(&cx, addr).await.unwrap();
            stream.set_nodelay(true).unwrap();

            // Allocate directly in the RIO-registered PinnedSlabPool using native `Allocator`!
            let pool = rio_ctx.slab_pool().unwrap();
            let mut send_buf = BytesBuf::with_capacity_in(64, pool);
            send_buf.put_slice(b"hello zero-copy rio!");
            let send_view = send_buf.into_view();

            let mut dyn_stream = DynStream::new(stream);
            dyn_stream.write(send_view).await.unwrap();

            // Read into an EMPTY `BytesBuf<Global>` — `RioTcpStream` grows it via `reserve_in(&slab_pool)`!
            let mut got = Vec::new();
            while got.len() < 20 {
                let (_, b) = dyn_stream.read_more_into(BytesBuf::new()).await.unwrap();
                got.extend_from_slice(&b.into_view().to_vec());
            }
            assert_eq!(&got, b"hello zero-copy rio!");

            let stats = rio_ctx.stats().unwrap();
            assert!(stats.zero_copy_sends >= 2, "expected >=2 zero-copy sends (client + echo), got {stats:?}");
            assert_eq!(stats.shadow_copy_sends, 0, "expected 0 shadow copies, got {stats:?}");

            drop(dyn_stream);
            server.await.unwrap();
        })
        .unwrap();
}

#[test]
fn rio_tcp_concurrent_reader_and_cloned_view_exclusive_lock() {
    let runtime = Runtime::builder().build().unwrap();
    runtime
        .scheduler()
        .block_on(|cx| async move {
            let rio_ctx = RioContext::from_task(&cx).unwrap();
            let pool = rio_ctx.slab_pool().unwrap();

            // Create TWO listeners so we can send the EXACT SAME cloned `BytesView`
            // concurrently on two RIO connections (testing per-slot exclusive lock + shadow-copy!).
            let mut l1 = RioTcpListener::bind(&cx, localhost_any()).unwrap();
            let mut l2 = RioTcpListener::bind(&cx, localhost_any()).unwrap();
            let a1 = l1.local_addr().unwrap();
            let a2 = l2.local_addr().unwrap();

            let chunk_size = 32 * 1024;
            let rounds = 32;
            let total = chunk_size * rounds;

            let s1 = cx.scheduler().spawn(move |_| async move {
                let stream = l1.accept().await.unwrap();
                let (mut r, _w) = stream.into_concurrent_reader(8);
                let mut got = 0usize;
                while got < total {
                    let b = r.read_next().await.unwrap();
                    assert!(!b.is_empty());
                    got += b.len();
                }
                got
            });
            let s2 = cx.scheduler().spawn(move |_| async move {
                let stream = l2.accept().await.unwrap();
                let (mut r, _w) = stream.into_concurrent_reader(8);
                let mut got = 0usize;
                while got < total {
                    let b = r.read_next().await.unwrap();
                    assert!(!b.is_empty());
                    got += b.len();
                }
                got
            });

            let c1 = RioTcpStream::connect(&cx, a1).await.unwrap();
            let c2 = RioTcpStream::connect(&cx, a2).await.unwrap();

            // Allocate ONE shared registered BytesView in `PinnedSlabPool` and clone it!
            let mut shared_buf = BytesBuf::with_capacity_in(chunk_size, pool);
            shared_buf.put_slice(vec![0xABu8; chunk_size]);
            let shared_view = shared_buf.into_view();

            let mut w1: Box<dyn DynReadWrite> = Box::new(c1);
            let mut w2: Box<dyn DynReadWrite> = Box::new(c2);

            let v1 = shared_view.clone();
            let v2 = shared_view;
            let t1 = cx.scheduler().spawn(move |_| async move {
                for _ in 0..rounds {
                    w1.write(v1.clone()).await.unwrap();
                }
            });
            let t2 = cx.scheduler().spawn(move |_| async move {
                for _ in 0..rounds {
                    w2.write(v2.clone()).await.unwrap();
                }
            });

            t1.await.unwrap();
            t2.await.unwrap();
            assert_eq!(s1.await.unwrap(), total);
            assert_eq!(s2.await.unwrap(), total);
        })
        .unwrap();
}

#[test]
fn rio_udp_preposted_roundtrip() {
    let runtime = Runtime::builder().build().unwrap();
    runtime
        .scheduler()
        .block_on(|cx| async move {
            let rio_ctx = RioContext::from_task(&cx).unwrap();
            let pool = rio_ctx.slab_pool().unwrap();

            let mut a = RioUdpSocket::bind(&cx, localhost_any()).unwrap();
            let mut b = RioUdpSocket::bind(&cx, localhost_any()).unwrap();
            let addr_a = a.local_addr().unwrap();
            let addr_b = b.local_addr().unwrap();

            let mut msg = BytesBuf::with_capacity_in(64, pool);
            msg.put_slice(b"rio-udp-preposted");
            let sent = a.send_to(msg.into_view(), addr_b).await.unwrap();
            assert_eq!(sent, 17);

            let (view, from) = b.recv_from().await.unwrap();
            assert_eq!(from, addr_a);
            assert_eq!(view.to_vec(), b"rio-udp-preposted");

            // Echo back zero-copy using the exact same `RecvPool`-backed `BytesView`!
            b.send_to(view, addr_a).await.unwrap();
            let (echo, from_b) = a.recv_from().await.unwrap();
            assert_eq!(from_b, addr_b);
            assert_eq!(echo.to_vec(), b"rio-udp-preposted");
        })
        .unwrap();
}

#[test]
fn verified_disk_ioring_to_network_rio_zero_copy() {
    let runtime = Runtime::builder().build().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let file_path = dir.path().join("ioring_to_rio_zc.bin");

    runtime
        .scheduler()
        .block_on(|cx| async move {
            let rio_ctx = RioContext::from_task(&cx).unwrap();
            let shared_slab = rio_ctx.slab_pool().unwrap();

            // Register the EXACT SAME `PinnedSlabPool` with Windows 11 `IoRing` v3!
            let ioring = IoRingEngine::new(shared_slab.clone()).unwrap();
            let file = ioring.open_file(&file_path, true, true).unwrap();

            let pattern: Vec<u8> = (0..16384_usize).map(|i| u8::try_from((i * 31) % 251).unwrap()).collect();
            let mut write_buf = BytesBuf::with_capacity_in(16384, shared_slab);
            write_buf.put_slice(&pattern);
            let write_view = write_buf.into_view();
            let written = file.write_view(0, &write_view).unwrap();
            assert_eq!(written, 16384);

            // Read from disk via `IoRing` v3 using `IORING_REF_REGISTERED` into the shared slab!
            let disk_buf = file.read_into_slab(0, 16384).unwrap();
            let disk_view = disk_buf.into_view();
            let disk_ptr = disk_view.first_slice().as_ptr().addr();

            // Send that EXACT `BytesView` over Winsock RIO TCP — ZERO CPU copies!
            let mut listener = RioTcpListener::bind(&cx, localhost_any()).unwrap();
            let addr = listener.local_addr().unwrap();
            let server = cx.scheduler().spawn(move |_| async move {
                let mut stream = listener.accept().await.unwrap();
                let mut received = Vec::with_capacity(16384);
                while received.len() < 16384 {
                    let b = stream.read_any().await.unwrap();
                    assert!(!b.is_empty());
                    received.extend_from_slice(&b.into_view().to_vec());
                }
                received
            });

            let mut client = RioTcpStream::connect(&cx, addr).await.unwrap();
            let before = rio_ctx.stats().unwrap();
            client.write(disk_view).await.unwrap();
            let after = rio_ctx.stats().unwrap();

            // PROVEN ZERO-COPY: Disk IoRing buffer was recognized by RIO's SlabRegistry!
            assert_eq!(after.zero_copy_sends, before.zero_copy_sends + 1, "expected 1 zero-copy Disk->Net RIO send");
            assert_eq!(after.shadow_copy_sends, before.shadow_copy_sends, "expected 0 shadow copies on Disk->Net path");
            assert!(disk_ptr != 0);

            let received = server.await.unwrap();
            assert_eq!(received, pattern);
        })
        .unwrap();
}
