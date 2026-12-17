// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! End-to-end tests for `arty_iocp`: TCP (`AcceptEx`/`ConnectEx`/vectored `WSASend`/
//! `RecvPool`/`IocpConcurrentReader`/`DynStream`/`Box<dyn DynReadWrite>`), `CancelIoEx` +
//! `MemoryGuard`, `DriverRole::Secondary` co-hosted with `arty_mio`, UDP, and File
//! (buffered + `FILE_FLAG_NO_BUFFERING` 4 KiB DMA + bounce fallback).

#![cfg(windows)]
#![allow(clippy::unwrap_used, reason = "integration tests")]

use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use arty::runtime::Runtime;
use arty_iocp::{IocpFile, IocpTcpListener, IocpTcpStream, IocpUdpSocket};
use arty_io_slab::RecvPool;
use arty_mio_io::MioUdpSocket;
use bytesbuf::{BytesBuf, BytesView};
use bytesbuf_io::{DynReadWrite, DynStream, Read as _, Write as _};
use rallocator::pinned::PinnedSlabPool;

fn localhost_any() -> SocketAddr {
    SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)
}

#[test]
fn iocp_tcp_vectored_recv_pool_and_dyn_rw() {
    let runtime = Runtime::builder().build().unwrap();
    runtime
        .scheduler()
        .block_on(|cx| async move {
            let pool = RecvPool::new(PinnedSlabPool::new(16 * 1024, 32).unwrap());
            let mut listener = IocpTcpListener::bind(&cx, localhost_any()).unwrap().with_recv_pool(pool.clone());
            let addr = listener.local_addr().unwrap();

            let server = cx.scheduler().spawn(move |_| async move {
                let stream = listener.accept().await.unwrap();
                let (mut r, mut w) = stream.into_split();
                loop {
                    let buf = r.read_any().await.unwrap();
                    if buf.is_empty() {
                        break;
                    }
                    w.write(buf.into_view()).await.unwrap();
                }
            });

            let stream = IocpTcpStream::connect(&cx, addr).await.unwrap().with_recv_pool(pool);
            stream.set_nodelay(true).unwrap();

            // Multi-slice vectored WSASend through zero-alloc DynStream
            let mut dyn_stream = DynStream::new(stream);
            let payload = BytesView::from_views([
                BytesView::from_static(b"hello "),
                BytesView::from_static(b"vectored "),
                BytesView::from_static(b"iocp!"),
            ]);
            dyn_stream.write(payload).await.unwrap();

            let mut received = Vec::new();
            while received.len() < 20 {
                let buf = dyn_stream.read_any().await.unwrap();
                assert!(!buf.is_empty());
                received.extend_from_slice(&buf.into_view().to_vec());
            }
            assert_eq!(&received, b"hello vectored iocp!");

            drop(dyn_stream);
            server.await.unwrap();
        })
        .unwrap();
}

#[test]
fn iocp_tcp_concurrent_pipelined_reader_and_boxed_dyn_rw() {
    let runtime = Runtime::builder().build().unwrap();
    runtime
        .scheduler()
        .block_on(|cx| async move {
            let pool = RecvPool::new(PinnedSlabPool::new(64 * 1024, 64).unwrap());
            let mut listener = IocpTcpListener::bind(&cx, localhost_any()).unwrap();
            let addr = listener.local_addr().unwrap();

            let total_bytes = 2 * 1024 * 1024; // 2 MiB
            let server = cx.scheduler().spawn(move |_| async move {
                let stream = listener.accept().await.unwrap();
                let mut boxed: Box<dyn DynReadWrite> = Box::new(stream);
                let chunk = BytesView::copied_from_slice(&vec![0x5Au8; 64 * 1024]);
                for _ in 0..(total_bytes / (64 * 1024)) {
                    boxed.write(chunk.clone()).await.unwrap();
                }
            });

            let stream = IocpTcpStream::connect(&cx, addr).await.unwrap().with_recv_pool(pool);
            let (mut reader, _w) = stream.into_concurrent_reader(8, 64 * 1024);
            let mut got = 0usize;
            while got < total_bytes {
                let buf = reader.read_next().await.unwrap();
                assert!(!buf.is_empty());
                let v = buf.into_view();
                assert!(v.slices().all(|s| s.iter().all(|&b| b == 0x5A)));
                got += v.len();
            }
            assert_eq!(got, total_bytes);
            server.await.unwrap();
        })
        .unwrap();
}

#[test]
fn iocp_cancel_io_ex_retains_memory_guard() {
    let runtime = Runtime::builder().build().unwrap();
    runtime
        .scheduler()
        .block_on(|cx| async move {
            let mut listener = IocpTcpListener::bind(&cx, localhost_any()).unwrap();
            let addr = listener.local_addr().unwrap();

            let server = cx.scheduler().spawn(move |_| async move {
                let _s = listener.accept().await.unwrap();
                // Keep socket open briefly without sending so client's read stays pending.
                std::thread::sleep(std::time::Duration::from_millis(30));
            });

            let mut client = IocpTcpStream::connect(&cx, addr).await.unwrap();
            let buf = BytesBuf::with_capacity(4096);
            {
                let mut read_fut = std::pin::pin!(client.read_more_into(buf));
                let waker = std::task::Waker::noop();
                let mut task_cx = std::task::Context::from_waker(waker);
                let poll = read_fut.as_mut().poll(&mut task_cx);
                assert!(poll.is_pending(), "read must be pending while server sends nothing");
                // Dropping `read_fut` here triggers `CancelIoEx` while kernel retains `MemoryGuard`!
            }
            server.await.unwrap();
        })
        .unwrap();
}

#[test]
fn iocp_secondary_driver_cohosted_with_mio_primary() {
    let runtime = Runtime::builder().build().unwrap();
    runtime
        .scheduler()
        .block_on(|cx| async move {
            // Initialize `arty_mio` FIRST so `arty_mio` claims `DriverRole::Primary`
            // and `arty_iocp` runs in `DriverRole::Secondary` with its OS waiter thread!
            let _mio_udp = MioUdpSocket::bind(&cx, localhost_any()).unwrap();

            let a = IocpUdpSocket::bind(&cx, localhost_any()).unwrap();
            let b = IocpUdpSocket::bind(&cx, localhost_any()).unwrap();
            let addr_b = b.local_addr().unwrap();

            a.send_to(BytesView::from_static(b"secondary-iocp-ok"), addr_b).await.unwrap();
            let (n, _peer, buf) = b.recv_from_into(BytesBuf::with_capacity(64), 64).await.unwrap();
            assert_eq!(n, 17);
            assert_eq!(buf.into_view().to_vec(), b"secondary-iocp-ok");
        })
        .unwrap();
}

#[test]
fn iocp_udp_and_file_buffered_plus_no_buffering_dma() {
    let runtime = Runtime::builder().build().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let buffered_path = dir.path().join("iocp_buffered.bin");
    let dma_path = dir.path().join("iocp_dma.bin");

    runtime
        .scheduler()
        .block_on(|cx| async move {
            // 1) UDP with RecvPool
            let pool = RecvPool::new(PinnedSlabPool::new(4096, 16).unwrap());
            let u1 = IocpUdpSocket::bind(&cx, localhost_any()).unwrap();
            let u2 = IocpUdpSocket::bind(&cx, localhost_any()).unwrap();
            let u2_addr = u2.local_addr().unwrap();
            u1.send_to(BytesView::from_static(b"iocp-udp-msg"), u2_addr).await.unwrap();
            let (view, from) = u2.recv_from_pool(&pool).await.unwrap();
            assert_eq!(from, u1.local_addr().unwrap());
            assert_eq!(view.to_vec(), b"iocp-udp-msg");

            // 2) Buffered overlapped file
            let bf = IocpFile::open(&cx, &buffered_path, true, true, false).unwrap();
            bf.write_at(0, BytesView::from_static(b"buffered overlapped")).await.unwrap();
            let (n, buf) = bf.read_at(9, 10, BytesBuf::with_capacity(32)).await.unwrap();
            assert_eq!(n, 10);
            assert_eq!(buf.into_view().to_vec(), b"overlapped");

            // 3) FILE_FLAG_NO_BUFFERING 4 KiB direct DMA + unaligned bounce fallback
            let df = IocpFile::open(&cx, &dma_path, true, true, true).unwrap();
            let mut aligned_buf = BytesBuf::with_capacity_aligned(8192, 4096);
            assert_eq!(aligned_buf.first_unfilled_slice().as_ptr().addr() & 4095, 0);
            let pattern: Vec<u8> = (0..8192_usize).map(|i| u8::try_from(i % 251).unwrap()).collect();
            aligned_buf.put_slice(&pattern);
            let aligned_view = aligned_buf.into_view();
            assert_eq!(aligned_view.first_slice().as_ptr().addr() & 4095, 0);
            let written = df.write_at(0, aligned_view).await.unwrap();
            assert_eq!(written, 8192);

            // Direct zero-copy 4 KiB aligned DMA read
            let dma_dst = BytesBuf::with_capacity_aligned(8192, 4096);
            let (n, dma_dst) = df.read_at(0, 8192, dma_dst).await.unwrap();
            assert_eq!(n, 8192);
            assert_eq!(dma_dst.into_view().to_vec(), pattern);

            // Unaligned offset & length triggers automatic 4 KiB bounce fallback cleanly!
            let (n, unaligned_dst) = df.read_at(13, 100, BytesBuf::with_capacity(128)).await.unwrap();
            assert_eq!(n, 100);
            assert_eq!(unaligned_dst.into_view().to_vec(), &pattern[13..113]);
        })
        .unwrap();
}
