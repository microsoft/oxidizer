// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! End-to-end UX integration tests for `arty_io`.
//!
//! Exercises live OS `TCP`, `UDP`, file, `IOCP`, `RIO`, `IoRing`, and `io_uring` syscalls unsupported by Miri;
//! unsafe slab, lock-free bitmap freelist, TLS magazine, `RecvPool`, and `SlabRegistry` invariants
//! remain covered under Miri via `arty_io --lib`.

#![cfg(not(miri))]
#![allow(clippy::unwrap_used, reason = "integration tests")]

use std::io::ErrorKind;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use arty::runtime::Runtime;
use arty_io::config::{FileBackend, IoConfig, NetBackend, configure};
use arty_io::fs::{DirectIo, File, OpenOptions};
use arty_io::net::{TcpListener, TcpStream, UdpSocket};
#[cfg(any(windows, target_os = "linux"))]
use arty_io::pool::PinnedSlabPool;
use bytesbuf::{BytesBuf, BytesView};
use bytesbuf_io::dynamic::{DynReadWrite, DynStream};
use bytesbuf_io::ext::ReadExt as _;
use bytesbuf_io::{Read as _, Write as _};

fn localhost_any() -> SocketAddr {
    SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)
}

#[test]
fn zero_ceremony_auto_defaults_tcp_udp_file() {
    let runtime = Runtime::builder().build().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let file_path = dir.path().join("auto_defaults.bin");

    runtime
        .scheduler()
        .block_on(|cx| async move {
            // 1) TCP with zero configuration
            let mut listener = TcpListener::bind(&cx, localhost_any()).unwrap();
            let addr = listener.local_addr().unwrap();
            let server = cx.scheduler().spawn(move |_| async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                let req = stream.read_exactly(21).await.unwrap();
                stream.write(req).await.unwrap();
            });
            let mut client = TcpStream::connect(&cx, addr).await.unwrap();
            client.set_nodelay(true).unwrap();
            client.write(BytesView::from_static(b"hello unified arty_io")).await.unwrap();
            let mut reply = Vec::new();
            while reply.len() < 21 {
                let b = client.read().await.unwrap();
                assert!(!b.is_empty());
                reply.extend_from_slice(&b.into_view().to_vec());
            }
            assert_eq!(&reply, b"hello unified arty_io");
            server.await.unwrap();

            // 2) UDP with zero configuration
            let mut u1 = UdpSocket::bind(&cx, localhost_any()).unwrap();
            let mut u2 = UdpSocket::bind(&cx, localhost_any()).unwrap();
            u1.send_to(BytesView::from_static(b"udp-auto"), u2.local_addr().unwrap())
                .await
                .unwrap();
            let (v, from) = u2.recv_from().await.unwrap();
            assert_eq!(from, u1.local_addr().unwrap());
            assert_eq!(v.to_vec(), b"udp-auto");

            // 3) File with zero configuration (positioned + sequential Read/Write traits)
            let mut f = File::open(
                &cx,
                &file_path,
                OpenOptions::new().read(true).write(true).create(true).truncate(true),
            )
            .unwrap();
            f.write(BytesView::from_static(b"auto-file-")).await.unwrap();
            f.write(BytesView::from_static(b"data")).await.unwrap();
            assert_eq!(f.position(), 14);
            f.set_position(0);
            assert_eq!(f.read_exactly(14).await.unwrap().to_vec(), b"auto-file-data");
            assert_eq!(f.read().await.unwrap().len(), 0);
            assert_eq!(f.read_at(5, 4).await.unwrap().to_vec(), b"file");

            // 4) Late configure() after lazy Auto init must fail loudly with AlreadyExists!
            let late = configure(&cx, IoConfig::default());
            assert_eq!(late.unwrap_err().kind(), ErrorKind::AlreadyExists);
        })
        .unwrap();
}

#[cfg(windows)]
#[test]
fn configure_override_to_rio_and_duplicate_guard() {
    let runtime = Runtime::builder().build().unwrap();
    runtime
        .scheduler()
        .block_on(|cx| async move {
            configure(
                &cx,
                IoConfig::new()
                    .net(NetBackend::Rio)
                    .file(FileBackend::Auto)
                    .slab_pool(64 * 1024, 64),
            )
            .unwrap();

            // Second configure() must return AlreadyExists rather than silently ignoring options.
            let dup = configure(&cx, IoConfig::new().net(NetBackend::Iocp));
            assert_eq!(dup.unwrap_err().kind(), ErrorKind::AlreadyExists);

            let mut listener = TcpListener::bind(&cx, localhost_any()).unwrap();
            let addr = listener.local_addr().unwrap();

            let server = cx.scheduler().spawn(move |_| async move {
                let (mut s, _) = listener.accept().await.unwrap();
                let req = s.read_exactly(22).await.unwrap();
                s.write(req).await.unwrap();
            });

            let mut client = TcpStream::connect(&cx, addr).await.unwrap();

            let pool = PinnedSlabPool::for_worker(&cx).unwrap().unwrap();
            let mut tx = BytesBuf::with_capacity_in(64, pool);
            tx.put_slice(b"configured-rio-default");
            client.write(tx.into_view()).await.unwrap();

            let mut rx = Vec::new();
            while rx.len() < 22 {
                rx.extend_from_slice(&client.read().await.unwrap().into_view().to_vec());
            }
            assert_eq!(&rx, b"configured-rio-default");
            server.await.unwrap();

            // RIO UDP roundtrip on the same configured runtime
            let mut u1 = UdpSocket::bind(&cx, localhost_any()).unwrap();
            let mut u2 = UdpSocket::bind(&cx, localhost_any()).unwrap();
            u1.send_to(BytesView::from_static(b"rio-udp"), u2.local_addr().unwrap())
                .await
                .unwrap();
            let (v, from) = u2.recv_from().await.unwrap();
            assert_eq!(from, u1.local_addr().unwrap());
            assert_eq!(v.to_vec(), b"rio-udp");
        })
        .unwrap();
}

#[test]
fn file_and_tcp_share_dyn_read_write_trait_objects() {
    let runtime = Runtime::builder().build().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let file_path = dir.path().join("dyn_file.bin");

    runtime
        .scheduler()
        .block_on(|cx| async move {
            let mut listener = TcpListener::bind(&cx, localhost_any()).unwrap();
            let addr = listener.local_addr().unwrap();
            let server = cx.scheduler().spawn(move |_| async move {
                let (mut s, _) = listener.accept().await.unwrap();
                let req = s.read_exactly(11).await.unwrap();
                s.write(req).await.unwrap();
            });

            let tcp = TcpStream::connect(&cx, addr).await.unwrap();
            let file = File::open(
                &cx,
                &file_path,
                OpenOptions::new().read(true).write(true).create(true).truncate(true),
            )
            .unwrap();

            // Both `TcpStream` and `File` fit into one heterogeneous `Vec<Box<dyn DynReadWrite>>`.
            let mut endpoints: Vec<Box<dyn DynReadWrite>> = vec![Box::new(tcp), Box::new(file)];
            endpoints[0].write(BytesView::from_static(b"tcp-via-dyn")).await.unwrap();
            assert_eq!(endpoints[0].read_exactly(11).await.unwrap().to_vec(), b"tcp-via-dyn");

            endpoints[1].write(BytesView::from_static(b"file-via-dyn")).await.unwrap();
            drop(endpoints);
            server.await.unwrap();

            // Re-open and read through `DynStream`.
            let ro = File::open(&cx, &file_path, OpenOptions::new().read(true)).unwrap();
            let mut dyn_file = DynStream::new(ro);
            assert_eq!(dyn_file.read_exactly(12).await.unwrap().to_vec(), b"file-via-dyn");
        })
        .unwrap();
}

#[cfg(windows)]
#[test]
fn direct_io_dma_file_and_unaligned_bounce() {
    let runtime = Runtime::builder().build().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let p_dma = dir.path().join("dma.bin");

    runtime
        .scheduler()
        .block_on(|cx| async move {
            let dma_file = File::open(
                &cx,
                &p_dma,
                OpenOptions::new()
                    .read(true)
                    .write(true)
                    .create(true)
                    .truncate(true)
                    .direct_io(DirectIo::Require),
            )
            .unwrap();
            let mut ab = BytesBuf::with_capacity_aligned(4096, 4096);
            let pat: Vec<u8> = (0..4096_usize).map(|i| u8::try_from(i % 251).unwrap()).collect();
            ab.put_slice(&pat);
            dma_file.write_at(0, ab.into_view()).await.unwrap();
            let (n, unaligned) = dma_file.read_at_into(17, 64, BytesBuf::with_capacity(64)).await.unwrap();
            assert_eq!(n, 64);
            assert_eq!(unaligned.into_view().to_vec(), &pat[17..81]);
        })
        .unwrap();
}

#[cfg(windows)]
#[test]
fn iocp_cancel_io_ex_retains_memory_guard() {
    use std::alloc::{AllocError, Allocator, Global, Layout};
    use std::ptr::NonNull;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Clone)]
    struct TrackingAlloc(Arc<AtomicUsize>);

    // SAFETY: Delegates directly to `Global` while counting live allocations.
    unsafe impl Allocator for TrackingAlloc {
        fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
            let ptr = Global.allocate(layout)?;
            self.0.fetch_add(1, Ordering::AcqRel);
            Ok(ptr)
        }

        unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
            // SAFETY: Forwarding to `Global::deallocate`.
            unsafe { Global.deallocate(ptr, layout) };
            self.0.fetch_sub(1, Ordering::AcqRel);
        }
    }

    let live_allocs = Arc::new(AtomicUsize::new(0));
    let alloc = TrackingAlloc(Arc::clone(&live_allocs));
    let runtime = Runtime::builder().build().unwrap();
    runtime
        .scheduler()
        .block_on(|cx| async move {
            let mut l_cancel = TcpListener::bind(&cx, localhost_any()).unwrap();
            let a_cancel = l_cancel.local_addr().unwrap();
            let s_cancel = cx.scheduler().spawn(move |_| async move {
                let (mut s, _) = l_cancel.accept().await.unwrap();
                // Wait for client's second probe so the server stays open while the first read is cancelled.
                let probe = s.read_exactly(12).await.unwrap();
                assert_eq!(probe.to_vec(), b"after-cancel");
                s.write(BytesView::from_static(b"ok")).await.unwrap();
            });
            let mut c_cancel = TcpStream::connect(&cx, a_cancel).await.unwrap();
            let buf = BytesBuf::with_capacity_in(4096, alloc);
            assert_eq!(live_allocs.load(Ordering::Acquire), 1);
            {
                let mut fut = std::pin::pin!(c_cancel.read_into(buf));
                let mut tcx = std::task::Context::from_waker(std::task::Waker::noop());
                assert!(fut.as_mut().poll(&mut tcx).is_pending());
                // Drop pending future -> CancelIoEx while MemoryGuard stays pinned until completion drains.
            }
            // Drive real I/O on the same IOCP port so cancelled completion drains cleanly.
            c_cancel.write(BytesView::from_static(b"after-cancel")).await.unwrap();
            let reply = c_cancel.read_exactly(2).await.unwrap();
            assert_eq!(reply.to_vec(), b"ok");
            s_cancel.await.unwrap();
            // After IOCP drains the cancelled completion, the MemoryGuard must have been released.
            assert_eq!(live_allocs.load(Ordering::Acquire), 0);
        })
        .unwrap();
}

#[cfg(windows)]
#[test]
fn rio_cloned_view_concurrent_writes_and_concurrent_reader() {
    let runtime = Runtime::builder().build().unwrap();
    runtime
        .scheduler()
        .block_on(|cx| async move {
            configure(&cx, IoConfig::new().net(NetBackend::Rio)).unwrap();

            let mut l1 = TcpListener::bind(&cx, localhost_any()).unwrap();
            let mut l2 = TcpListener::bind(&cx, localhost_any()).unwrap();
            let a1 = l1.local_addr().unwrap();
            let a2 = l2.local_addr().unwrap();

            let chunk = 32 * 1024;
            let rounds = 24;
            let total = chunk * rounds;

            let r1 = cx.scheduler().spawn(move |_| async move {
                let (s, _) = l1.accept().await.unwrap();
                let (mut r, _) = s.into_concurrent_reader(8);
                let mut got = 0;
                loop {
                    let b = r.read().await.unwrap();
                    if b.is_empty() {
                        break;
                    }
                    got += b.len();
                }
                got
            });
            let r2 = cx.scheduler().spawn(move |_| async move {
                let (s, _) = l2.accept().await.unwrap();
                let (mut r, _) = s.into_concurrent_reader(8);
                let mut got = 0;
                loop {
                    let b = r.read().await.unwrap();
                    if b.is_empty() {
                        break;
                    }
                    got += b.len();
                }
                got
            });

            let mut c1 = TcpStream::connect(&cx, a1).await.unwrap();
            let mut c2 = TcpStream::connect(&cx, a2).await.unwrap();
            assert!(!c1.tx_allocator().is_global());
            let pool = PinnedSlabPool::for_worker(&cx).unwrap().unwrap();
            assert_eq!(
                c1.tx_allocator().preferred_block_size(),
                std::num::NonZeroUsize::new(pool.slot_size())
            );
            let mut sb = BytesBuf::with_capacity_in(chunk, pool);
            sb.put_byte_repeated(0xCD, chunk);
            let shared_view = sb.into_view();

            let v1 = shared_view.clone();
            let v2 = shared_view;
            let t1 = cx.scheduler().spawn(move |_| async move {
                for _ in 0..rounds {
                    c1.write(v1.clone()).await.unwrap();
                }
                c1.shutdown().await.unwrap();
            });
            let t2 = cx.scheduler().spawn(move |_| async move {
                for _ in 0..rounds {
                    c2.write(v2.clone()).await.unwrap();
                }
                c2.shutdown().await.unwrap();
            });
            t1.await.unwrap();
            t2.await.unwrap();
            assert_eq!(r1.await.unwrap(), total);
            assert_eq!(r2.await.unwrap(), total);
        })
        .unwrap();
}

#[test]
fn multi_worker_arty_relocation_and_concurrent_connections() {
    let runtime = Runtime::builder().build().unwrap();
    runtime
        .scheduler()
        .block_on(|cx| async move {
            let mut listener = TcpListener::bind(&cx, localhost_any()).unwrap();
            let addr = listener.local_addr().unwrap();

            let server = cx.scheduler().spawn(move |scx| async move {
                let mut tasks = Vec::new();
                for _ in 0..8 {
                    let (mut s, _) = listener.accept().await.unwrap();
                    tasks.push(scx.scheduler().spawn(move |_| async move {
                        let req = s.read_exactly(1024).await.unwrap();
                        s.write(req).await.unwrap();
                        s.shutdown().await.unwrap();
                    }));
                }
                for t in tasks {
                    t.await.unwrap();
                }
            });

            let mut clients = Vec::new();
            for i in 0..8_u8 {
                clients.push(cx.scheduler().spawn(move |ccx| async move {
                    let mut c = TcpStream::connect(&ccx, addr).await.unwrap();
                    let payload = vec![i.wrapping_add(1); 1024];
                    c.write(BytesBuf::from_slice(&payload).into_view()).await.unwrap();
                    let mut got = Vec::with_capacity(1024);
                    while got.len() < 1024 {
                        let b = c.read().await.unwrap();
                        if b.is_empty() {
                            break;
                        }
                        got.extend_from_slice(&b.into_view().to_vec());
                    }
                    assert_eq!(got, payload);
                    c.shutdown().await.unwrap();
                }));
            }
            for c in clients {
                c.await.unwrap();
            }
            server.await.unwrap();
        })
        .unwrap();
}

async fn generic_protocol_echo<S>(stream: &mut S, payload: &[u8]) -> Vec<u8>
where
    S: bytesbuf_io::Read + bytesbuf_io::Write,
    <S as bytesbuf_io::Read>::Error: std::fmt::Debug,
    <S as bytesbuf_io::Write>::Error: std::fmt::Debug,
{
    stream.write(BytesBuf::from_slice(payload).into_view()).await.unwrap();
    let mut out = Vec::with_capacity(payload.len());
    while out.len() < payload.len() {
        let b = stream.read().await.unwrap();
        if b.is_empty() {
            break;
        }
        out.extend_from_slice(&b.into_view().to_vec());
    }
    out
}

#[test]
fn generic_protocol_handler_full_duplex_split_and_readiness_config() {
    let runtime = Runtime::builder().build().unwrap();
    runtime
        .scheduler()
        .block_on(|cx| async move {
            configure(&cx, IoConfig::new().net(NetBackend::Readiness)).unwrap();

            let mut listener = TcpListener::bind(&cx, localhost_any()).unwrap();
            let addr = listener.local_addr().unwrap();

            let server = cx.scheduler().spawn(move |scx| async move {
                let (s, _) = listener.accept().await.unwrap();
                let (mut r, mut w) = s.into_split();
                let (tx, mut rx) = futures::channel::mpsc::unbounded::<BytesView>();
                let writer = scx.scheduler().spawn(move |_| async move {
                    use futures::StreamExt as _;
                    while let Some(v) = rx.next().await {
                        w.write(v).await.unwrap();
                    }
                    let _ = w.shutdown().await;
                });
                loop {
                    let b = r.read().await.unwrap();
                    if b.is_empty() {
                        break;
                    }
                    tx.unbounded_send(b.into_view()).unwrap();
                }
                drop(tx);
                writer.await.unwrap();
            });

            let mut client = TcpStream::connect(&cx, addr).await.unwrap();
            assert_eq!(generic_protocol_echo(&mut client, b"static-generic").await, b"static-generic");

            let mut dyn_slot = DynStream::new(client);
            assert_eq!(generic_protocol_echo(&mut dyn_slot, b"dyn-slot-generic").await, b"dyn-slot-generic");
            drop(dyn_slot);
            server.await.unwrap();
        })
        .unwrap();
}

#[test]
fn readiness_and_blocking_pool_work_without_io_uring_slabs() {
    let runtime = Runtime::builder().build().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("readiness_fallback.bin");
    runtime
        .scheduler()
        .block_on(|cx| async move {
            configure(&cx, IoConfig::new().net(NetBackend::Readiness).file(FileBackend::BlockingPool)).unwrap();
            #[cfg(target_os = "linux")]
            assert!(
                PinnedSlabPool::for_worker(&cx).unwrap().is_none(),
                "Readiness + BlockingPool must not allocate or retain io_uring worker slabs"
            );

            let mut listener = TcpListener::bind(&cx, localhost_any()).unwrap();
            let addr = listener.local_addr().unwrap();
            let server = cx.scheduler().spawn(move |_| async move {
                let (mut s, _) = listener.accept().await.unwrap();
                let req = s.read_exactly(12).await.unwrap();
                s.write(req).await.unwrap();
            });
            let mut client = TcpStream::connect(&cx, addr).await.unwrap();
            assert!(client.tx_allocator().is_global());
            client.write(BytesView::from_static(b"no-slab-need")).await.unwrap();
            let reply = client.read_exactly(12).await.unwrap();
            assert_eq!(reply, b"no-slab-need");
            server.await.unwrap();

            let file = File::open(&cx, &path, OpenOptions::new().read(true).write(true).create(true).truncate(true)).unwrap();
            assert!(file.tx_allocator().is_global());
            file.write_at(0, BytesView::from_static(b"blocking-ok")).await.unwrap();
            assert_eq!(file.read_at(0, 11).await.unwrap(), b"blocking-ok");
        })
        .unwrap();
}

#[test]
fn file_eof_and_offset_consistency_across_all_backends() {
    let dir = tempfile::tempdir().unwrap();
    let backends: &[FileBackend] = &[
        FileBackend::BlockingPool,
        #[cfg(windows)]
        FileBackend::Iocp,
        #[cfg(windows)]
        FileBackend::IoRing,
        #[cfg(target_os = "linux")]
        FileBackend::Auto,
    ];

    for (idx, &backend) in backends.iter().enumerate() {
        let runtime = Runtime::builder().build().unwrap();
        let p = dir.path().join(format!("eof_{idx}.bin"));
        runtime
            .scheduler()
            .block_on(move |cx| async move {
                configure(&cx, IoConfig::new().file(backend)).unwrap();
                let mut f = File::open(&cx, &p, OpenOptions::new().read(true).write(true).create(true).truncate(true)).unwrap();

                f.write_at(10, BytesView::from_static(b"0123456789")).await.unwrap();
                let mid = f.read_at(12, 100).await.unwrap();
                assert_eq!(mid.to_vec(), b"23456789", "backend={backend:?}");

                let eof = f.read_at(100, 64).await.unwrap();
                assert!(eof.is_empty(), "past-EOF read should return empty view on {backend:?}");

                // Sequential Read/Write cursor consistency
                f.set_position(10);
                assert_eq!(f.read_exactly(10).await.unwrap().to_vec(), b"0123456789");
                assert_eq!(f.position(), 20);
            })
            .unwrap();
    }
}

#[cfg(windows)]
#[test]
fn ioring_concurrent_async_reads_and_cancellation() {
    use std::sync::Arc;

    let runtime = Runtime::builder().build().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("ioring_async_concurrent.bin");

    runtime
        .scheduler()
        .block_on(|cx| async move {
            configure(&cx, IoConfig::new().file(FileBackend::IoRing)).unwrap();
            let file = Arc::new(File::open(&cx, &p, OpenOptions::new().read(true).write(true).create(true).truncate(true)).unwrap());

            // Write 32 x 4 KiB blocks concurrently via async IoRing.
            let mut writers = Vec::new();
            for i in 0..32_u64 {
                let f = Arc::clone(&file);
                writers.push(cx.scheduler().spawn(move |_| async move {
                    let byte = u8::try_from((i + 1) * 7 % 251).unwrap();
                    let mut buf = BytesBuf::with_capacity(4096);
                    buf.put_byte_repeated(byte, 4096);
                    let written = f.write_at(i * 4096, buf.into_view()).await.unwrap();
                    assert_eq!(written, 4096);
                }));
            }
            for w in writers {
                w.await.unwrap();
            }

            // Read all 32 blocks concurrently via async IoRing and verify contents.
            let mut readers = Vec::new();
            for i in 0..32_u64 {
                let f = Arc::clone(&file);
                readers.push(cx.scheduler().spawn(move |_| async move {
                    let expected = u8::try_from((i + 1) * 7 % 251).unwrap();
                    let view = f.read_at(i * 4096, 4096).await.unwrap();
                    assert_eq!(view.len(), 4096);
                    assert!(view.to_vec().iter().all(|&b| b == expected));
                }));
            }
            for r in readers {
                r.await.unwrap();
            }

            // Drop a freshly submitted IoRing read future before awaiting it, then run
            // another read to prove the ring, MemoryGuard, and CQ stay completely healthy.
            {
                let mut fut = std::pin::pin!(file.read_at_into(0, 4096, BytesBuf::with_capacity(4096)));
                let mut tcx = std::task::Context::from_waker(std::task::Waker::noop());
                let _ = fut.as_mut().poll(&mut tcx);
            }
            let check = file.read_at(0, 16).await.unwrap();
            assert_eq!(check.len(), 16);
            assert!(check.to_vec().iter().all(|&b| b == 7));
        })
        .unwrap();
}

#[test]
fn concurrent_reader_read_exactly_preserves_leftover_bytes() {
    let runtime = Runtime::builder().build().unwrap();
    runtime
        .scheduler()
        .block_on(|cx| async move {
            let mut listener = TcpListener::bind(&cx, localhost_any()).unwrap();
            let addr = listener.local_addr().unwrap();

            let payload: Vec<u8> = (0..10_000_usize).map(|i| u8::try_from((i * 31) % 251).unwrap()).collect();
            let expected = payload.clone();

            let sender = cx.scheduler().spawn(move |_| async move {
                let (mut s, _) = listener.accept().await.unwrap();
                s.write(BytesBuf::from_slice(&payload).into_view()).await.unwrap();
                s.shutdown().await.unwrap();
            });

            let client = TcpStream::connect(&cx, addr).await.unwrap();
            let (mut reader, _writer) = client.into_concurrent_reader(4);

            // Read in uneven small slices across prefetched chunks, then drain the remainder via `read()`.
            let mut got = Vec::with_capacity(expected.len());
            for chunk_len in [7, 13, 1, 257, 1024, 333] {
                got.extend_from_slice(&reader.read_exactly(chunk_len).await.unwrap().to_vec());
            }
            loop {
                let b = reader.read().await.unwrap();
                if b.is_empty() {
                    break;
                }
                got.extend_from_slice(&b.into_view().to_vec());
            }

            assert_eq!(got, expected);
            sender.await.unwrap();
        })
        .unwrap();
}

#[test]
fn file_truncate_existing_without_create_and_direct_io_blocking_unsupported() {
    let dir = tempfile::tempdir().unwrap();
    let backends: &[FileBackend] = &[
        FileBackend::BlockingPool,
        #[cfg(windows)]
        FileBackend::Iocp,
        #[cfg(windows)]
        FileBackend::IoRing,
        #[cfg(target_os = "linux")]
        FileBackend::Auto,
    ];

    for (idx, &backend) in backends.iter().enumerate() {
        let runtime = Runtime::builder().build().unwrap();
        let existing_path = dir.path().join(format!("trunc_existing_{idx}.bin"));
        let missing_path = dir.path().join(format!("trunc_missing_{idx}.bin"));
        std::fs::write(&existing_path, b"0123456789abcdef").unwrap();

        runtime
            .scheduler()
            .block_on(move |cx| async move {
                configure(&cx, IoConfig::new().file(backend)).unwrap();

                // Missing file with create(false) + truncate(true) must fail with NotFound.
                let err = File::open(&cx, &missing_path, OpenOptions::new().write(true).truncate(true)).unwrap_err();
                assert_eq!(err.kind(), ErrorKind::NotFound, "backend={backend:?}");

                // Existing file with create(false) + truncate(true) must truncate to 0 bytes.
                let f = File::open(&cx, &existing_path, OpenOptions::new().read(true).write(true).truncate(true)).unwrap();
                let after = f.read_at(0, 64).await.unwrap();
                assert!(after.is_empty(), "existing file should be truncated on {backend:?}");

                // BlockingPool must reject DirectIo::Require instead of silently ignoring it.
                if backend == FileBackend::BlockingPool {
                    let err = File::open(&cx, &existing_path, OpenOptions::new().read(true).direct_io(DirectIo::Require)).unwrap_err();
                    assert_eq!(err.kind(), ErrorKind::Unsupported);
                }
            })
            .unwrap();
    }
}

#[test]
fn udp_fragmented_recv_buffer_and_many_span_send_across_backends() {
    let backends: &[NetBackend] = &[
        NetBackend::Readiness,
        #[cfg(windows)]
        NetBackend::Iocp,
        #[cfg(windows)]
        NetBackend::Rio,
        #[cfg(target_os = "linux")]
        NetBackend::Auto,
    ];

    for &backend in backends {
        let runtime = Runtime::builder().build().unwrap();
        runtime
            .scheduler()
            .block_on(move |cx| async move {
                configure(&cx, IoConfig::new().net(backend)).unwrap();

                let mut rx = UdpSocket::bind(&cx, localhost_any()).unwrap();
                let mut tx = UdpSocket::bind(&cx, localhost_any()).unwrap();
                let rx_addr = rx.local_addr().unwrap();

                // Build a 20-span view (> 16 WSABUF limit on IOCP) to exercise coalescing.
                let mut parts = Vec::with_capacity(20);
                let mut expected = Vec::new();
                for i in 0..20_u8 {
                    let chunk = vec![b'a' + (i % 26); 32];
                    expected.extend_from_slice(&chunk);
                    parts.push(BytesBuf::from_slice(&chunk).into_view());
                }
                let multi_span = BytesView::from_views(parts);
                assert!(multi_span.slices().len() > 16);

                // Fragmented destination buffer with only 8 bytes in its first unfilled span.
                let mut frag_buf = BytesBuf::with_capacity(16);
                let mut split_head = frag_buf.split_off_remaining(8);
                split_head.put_slice(b"HEAD");
                let mut dst = BytesBuf::new();
                dst.reserve(8);
                let _ = split_head;
                // Ensure `first_unfilled_slice().len()` is smaller than `expected.len()` so
                // `recv_from_into` must reserve a contiguous span instead of silently truncating.
                dst.put_slice(b"P");

                let sent = tx.send_to(multi_span, rx_addr).await.unwrap();
                assert_eq!(sent, expected.len(), "backend={backend:?}");

                let (n, _peer, out_buf) = rx.recv_from_into(dst, expected.len()).await.unwrap();
                assert_eq!(n, expected.len(), "backend={backend:?}");
                let bytes = out_buf.into_view().to_vec();
                assert_eq!(&bytes[0..1], b"P", "backend={backend:?}");
                assert_eq!(&bytes[1..], expected.as_slice(), "backend={backend:?}");
            })
            .unwrap();
    }
}

#[cfg(windows)]
#[test]
fn rio_udp_rejects_oversized_datagram_and_survives_recv_cancellation() {
    let runtime = Runtime::builder().build().unwrap();
    runtime
        .scheduler()
        .block_on(|cx| async move {
            configure(&cx, IoConfig::new().net(NetBackend::Rio).slab_pool(4096, 64)).unwrap();

            let mut rx = UdpSocket::bind(&cx, localhost_any()).unwrap();
            let mut tx = UdpSocket::bind(&cx, localhost_any()).unwrap();
            let rx_addr = rx.local_addr().unwrap();

            // Datagram larger than the configured 4096-byte RIO slab slot must fail with InvalidInput.
            let oversized = BytesBuf::from_slice(&vec![0x5a; 8192]).into_view();
            let err = tx.send_to(oversized, rx_addr).await.unwrap_err();
            assert_eq!(err.kind(), ErrorKind::InvalidInput);

            // Cancel a pending `recv_from` future several times, then send a real datagram
            // and verify the socket still receives it cleanly without leaking address slots.
            for _ in 0..4 {
                let mut fut = std::pin::pin!(rx.recv_from());
                let mut tcx = std::task::Context::from_waker(std::task::Waker::noop());
                assert!(fut.as_mut().poll(&mut tcx).is_pending());
            }

            tx.send_to(BytesView::from_static(b"after-rio-cancel"), rx_addr).await.unwrap();
            let (pkt, _) = rx.recv_from().await.unwrap();
            assert_eq!(pkt.to_vec(), b"after-rio-cancel");
        })
        .unwrap();
}

#[cfg(windows)]
#[test]
fn ioring_file_read_falls_back_when_single_slot_rx_pool_is_retained() {
    let runtime = Runtime::builder().build().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("single-slot.bin");
    std::fs::write(&path, b"first-half|second-half").unwrap();

    runtime
        .scheduler()
        .block_on(move |cx| async move {
            configure(&cx, IoConfig::new().file(FileBackend::IoRing).rx_slab_pool(4096, 1)).unwrap();

            let file = File::open(&cx, &path, OpenOptions::new().read(true)).unwrap();
            // Retain the first read result (holding the single registered RX slab slot).
            let first = file.read_at(0, 10).await.unwrap();
            assert_eq!(first.to_vec(), b"first-half");

            // Second read while the pool is exhausted must fall back cleanly rather than WouldBlock.
            let second = file.read_at(11, 11).await.unwrap();
            assert_eq!(second.to_vec(), b"second-half");
            drop(first);
        })
        .unwrap();
}

#[cfg(windows)]
#[test]
fn rio_udp_canceled_acquire_buf_does_not_leak_addr_slots() {
    let runtime = Runtime::builder().build().unwrap();
    runtime
        .scheduler()
        .block_on(|cx| async move {
            configure(&cx, IoConfig::new().net(NetBackend::Rio)).unwrap();

            let one_slot = arty_io::pool::RecvPool::new(PinnedSlabPool::new(4096, 1).unwrap());
            let mut rx = UdpSocket::builder(&cx).recv_pool(one_slot).bind(localhost_any()).unwrap();
            let mut tx = UdpSocket::bind(&cx, localhost_any()).unwrap();
            let rx_addr = rx.local_addr().unwrap();

            // Receive one datagram and retain it so the 1-slot RX pool is exhausted and no
            // receive is preposted on `rx`.
            tx.send_to(BytesView::from_static(b"hold-slot"), rx_addr).await.unwrap();
            let held = rx.recv_from().await.unwrap().0;
            assert_eq!(held.to_vec(), b"hold-slot");

            // Repeatedly poll and cancel `recv_from()` while `acquire_buf_async()` is pending;
            // address slots must not be popped or leaked across cancellations.
            for _ in 0..24 {
                let mut fut = std::pin::pin!(rx.recv_from());
                let mut tcx = std::task::Context::from_waker(std::task::Waker::noop());
                assert!(fut.as_mut().poll(&mut tcx).is_pending());
            }

            // Releasing the retained buffer lets a subsequent receive post cleanly and receive.
            drop(held);
            let mut recv_fut = std::pin::pin!(rx.recv_from());
            let mut tcx = std::task::Context::from_waker(std::task::Waker::noop());
            assert!(recv_fut.as_mut().poll(&mut tcx).is_pending());
            tx.send_to(BytesView::from_static(b"after-many-cancels"), rx_addr).await.unwrap();
            let (pkt, _) = recv_fut.await.unwrap();
            assert_eq!(pkt.to_vec(), b"after-many-cancels");
        })
        .unwrap();
}

#[test]
fn concurrent_reader_read_cancellation_preserves_stream_bytes_across_backends() {
    let backends: &[NetBackend] = &[
        NetBackend::Readiness,
        #[cfg(windows)]
        NetBackend::Iocp,
        #[cfg(windows)]
        NetBackend::Rio,
        #[cfg(target_os = "linux")]
        NetBackend::Auto,
    ];

    for &backend in backends {
        let runtime = Runtime::builder().build().unwrap();
        runtime
            .scheduler()
            .block_on(move |cx| async move {
                configure(&cx, IoConfig::new().net(backend)).unwrap();

                let mut listener = TcpListener::bind(&cx, localhost_any()).unwrap();
                let addr = listener.local_addr().unwrap();

                let server = cx.scheduler().spawn(move |_| async move {
                    let (s, _) = listener.accept().await.unwrap();
                    s
                });

                let client = TcpStream::connect(&cx, addr).await.unwrap();
                let mut server_stream = server.await.unwrap();
                let (mut reader, _writer) = client.into_concurrent_reader(4);

                // Poll `read()` to `Pending` and drop it multiple times before the peer sends.
                for _ in 0..3 {
                    let mut fut = std::pin::pin!(reader.read());
                    let mut tcx = std::task::Context::from_waker(std::task::Waker::noop());
                    assert!(fut.as_mut().poll(&mut tcx).is_pending(), "backend={backend:?}");
                }

                // Peer sends first payload; the next `read()` must receive all bytes without skipping.
                server_stream.write(BytesView::from_static(b"first-chunk-")).await.unwrap();
                server_stream.write(BytesView::from_static(b"second-chunk")).await.unwrap();
                server_stream.shutdown().await.unwrap();

                let mut received = Vec::new();
                loop {
                    let buf = reader.read().await.unwrap();
                    if buf.is_empty() {
                        break;
                    }
                    received.extend_from_slice(&buf.into_view().to_vec());
                }
                assert_eq!(received, b"first-chunk-second-chunk", "backend={backend:?}");
            })
            .unwrap();
    }
}

#[cfg(windows)]
#[test]
fn rio_concurrent_reader_fallback_cancellation_preserves_stream_bytes() {
    let runtime = Runtime::builder().build().unwrap();
    runtime
        .scheduler()
        .block_on(|cx| async move {
            configure(&cx, IoConfig::new().net(NetBackend::Rio).rx_slab_pool(4096, 1)).unwrap();

            let mut listener = TcpListener::bind(&cx, localhost_any()).unwrap();
            let addr = listener.local_addr().unwrap();

            let server = cx.scheduler().spawn(move |_| async move {
                let (s, _) = listener.accept().await.unwrap();
                s
            });

            let client = TcpStream::connect(&cx, addr).await.unwrap();
            let mut server_stream = server.await.unwrap();
            let (mut reader, _writer) = client.into_concurrent_reader(1);

            // Collect the full marker while releasing intermediate buffers, retaining only the
            // final buffer so the 1-slot RX pool is exhausted and `pending` is empty.
            let marker = b"part1:";
            server_stream.write(BytesView::from_static(marker)).await.unwrap();
            let mut prefix = Vec::with_capacity(marker.len());
            let held = loop {
                let buf = reader.read().await.unwrap();
                assert!(!buf.is_empty());
                prefix.extend_from_slice(&buf.peek().to_vec());
                if prefix.len() >= marker.len() {
                    break buf;
                }
                drop(buf);
            };
            assert_eq!(prefix, marker);

            // Start a second read while the pool is empty, then release `held` so the
            // fallback path acquires the slot, posts `RIOReceive`, and returns `Pending`.
            // Dropping the future here must keep that fallback receive queued.
            {
                let mut fut = std::pin::pin!(reader.read());
                let mut tcx = std::task::Context::from_waker(std::task::Waker::noop());
                assert!(fut.as_mut().poll(&mut tcx).is_pending());
                drop(held);
                assert!(fut.as_mut().poll(&mut tcx).is_pending());
            }

            server_stream.write(BytesView::from_static(b"part2-preserved")).await.unwrap();
            server_stream.shutdown().await.unwrap();

            let mut tail = Vec::new();
            loop {
                let buf = reader.read().await.unwrap();
                if buf.is_empty() {
                    break;
                }
                tail.extend_from_slice(&buf.into_view().to_vec());
            }
            assert_eq!(tail, b"part2-preserved");
        })
        .unwrap();
}

#[cfg(windows)]
#[test]
fn windows_file_open_rejects_interior_nul_without_truncating_prefix() {
    let runtime = Runtime::builder().build().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let victim = dir.path().join("victim.txt");
    std::fs::write(&victim, b"precious-data").unwrap();

    let mut bad_os = victim.as_os_str().to_os_string();
    bad_os.push("\0suffix");
    let bad_path = std::path::PathBuf::from(bad_os);

    runtime
        .scheduler()
        .block_on(move |cx| async move {
            let err = File::open(&cx, &bad_path, OpenOptions::new().read(true).write(true).truncate(true)).unwrap_err();
            assert_eq!(err.kind(), ErrorKind::InvalidInput);
        })
        .unwrap();

    // Victim file must remain completely untouched.
    assert_eq!(std::fs::read(&victim).unwrap(), b"precious-data");
}

#[cfg(windows)]
#[test]
fn rio_honors_custom_recv_pool_on_tcp_and_udp() {
    let runtime = Runtime::builder().build().unwrap();
    runtime
        .scheduler()
        .block_on(|cx| async move {
            configure(&cx, IoConfig::new().net(NetBackend::Rio)).unwrap();

            let custom_slab = PinnedSlabPool::new(16 * 1024, 32).unwrap();
            let custom_recv = arty_io::pool::RecvPool::new(custom_slab);

            let mut listener = TcpListener::builder(&cx)
                .recv_pool(custom_recv.clone())
                .bind(localhost_any())
                .unwrap();
            let addr = listener.local_addr().unwrap();
            let server = cx.scheduler().spawn(move |_| async move {
                let (mut s, _) = listener.accept().await.unwrap();
                let req = s.read_exactly(15).await.unwrap();
                s.write(req).await.unwrap();
                s.shutdown().await.unwrap();
            });

            let mut client = TcpStream::builder(&cx).recv_pool(custom_recv.clone()).connect(addr).await.unwrap();
            client.write(BytesView::from_static(b"custom-rio-pool")).await.unwrap();
            let reply = client.read_exactly(15).await.unwrap();
            assert_eq!(reply, b"custom-rio-pool");
            server.await.unwrap();

            let mut u_rx = UdpSocket::builder(&cx).recv_pool(custom_recv).bind(localhost_any()).unwrap();
            let mut u_tx = UdpSocket::bind(&cx, localhost_any()).unwrap();
            u_tx.send_to(BytesView::from_static(b"custom-rio-udp"), u_rx.local_addr().unwrap())
                .await
                .unwrap();
            let (pkt, _) = u_rx.recv_from().await.unwrap();
            assert_eq!(pkt, b"custom-rio-udp");
        })
        .unwrap();
}

#[cfg(windows)]
#[test]
fn rio_many_sequential_custom_recv_pools_reclaim_registrations() {
    let runtime = Runtime::builder().build().unwrap();
    runtime
        .scheduler()
        .block_on(|cx| async move {
            configure(&cx, IoConfig::new().net(NetBackend::Rio)).unwrap();

            // Exceed `SlabRegistry`'s 16-entry capacity (20 > 16) with distinct custom TCP and UDP
            // `RecvPool`s on the same RIO worker; each dropped socket must deregister and reclaim
            // its RIO registration rather than exhausting a fixed registration table.
            let mut listener = TcpListener::bind(&cx, localhost_any()).unwrap();
            let tcp_addr = listener.local_addr().unwrap();
            let server = cx.scheduler().spawn(move |_| async move {
                for _ in 0..20 {
                    let (mut s, _) = listener.accept().await.unwrap();
                    let req = s.read_exactly(10).await.unwrap();
                    s.write(req).await.unwrap();
                    s.shutdown().await.unwrap();
                }
            });

            for idx in 0..20usize {
                let pool = arty_io::pool::RecvPool::new(PinnedSlabPool::new(4096, 4).unwrap());
                let mut client = TcpStream::builder(&cx).recv_pool(pool).connect(tcp_addr).await.unwrap();
                let payload = format!("tcp-msg-{idx:02}");
                client.write(BytesBuf::from_slice(payload.as_bytes()).into_view()).await.unwrap();
                let reply = client.read_exactly(10).await.unwrap();
                assert_eq!(reply, payload.as_bytes());
                client.shutdown().await.unwrap();
            }
            server.await.unwrap();

            let mut u_tx = UdpSocket::bind(&cx, localhost_any()).unwrap();
            for idx in 0..20usize {
                let pool = arty_io::pool::RecvPool::new(PinnedSlabPool::new(4096, 4).unwrap());
                let mut u_rx = UdpSocket::builder(&cx).recv_pool(pool).bind(localhost_any()).unwrap();
                let payload = format!("udp-msg-{idx:02}");
                u_tx.send_to(BytesBuf::from_slice(payload.as_bytes()).into_view(), u_rx.local_addr().unwrap())
                    .await
                    .unwrap();
                let (pkt, _) = u_rx.recv_from().await.unwrap();
                assert_eq!(pkt, payload.as_bytes());
            }
        })
        .unwrap();
}

#[cfg(windows)]
#[test]
fn rio_single_rx_slot_read_exactly_larger_than_pool_does_not_deadlock() {
    let runtime = Runtime::builder().build().unwrap();
    runtime
        .scheduler()
        .block_on(|cx| async move {
            configure(&cx, IoConfig::new().net(NetBackend::Rio).rx_slab_pool(65536, 1)).unwrap();

            let mut listener = TcpListener::bind(&cx, localhost_any()).unwrap();
            let addr = listener.local_addr().unwrap();
            let payload: Vec<u8> = (0..131_072_usize).map(|i| u8::try_from((i * 31) % 251).unwrap()).collect();
            let expected = payload.clone();

            let server = cx.scheduler().spawn(move |_| async move {
                let (mut s, _) = listener.accept().await.unwrap();
                s.write(BytesBuf::from_slice(&payload).into_view()).await.unwrap();
                s.write(BytesView::from_static(b"tail-while-held")).await.unwrap();
                s.shutdown().await.unwrap();
            });

            let mut client = TcpStream::connect(&cx, addr).await.unwrap();
            // Retains the single 64 KiB RX slot in `read_exactly`'s accumulating buffer;
            // subsequent reads must stage through the kernel-only RX pool without deadlocking.
            let got = client.read_exactly(expected.len()).await.unwrap();
            assert_eq!(got.to_vec(), expected);

            // While `got` still holds the sole RX slot, reading into an unregistered Global
            // buffer must also complete via the kernel-only RX staging pool.
            let mut tail = BytesBuf::with_capacity(64);
            while tail.len() < b"tail-while-held".len() {
                let (n, buf) = client.read_at_most_into(b"tail-while-held".len() - tail.len(), tail).await.unwrap();
                tail = buf;
                assert!(n > 0);
            }
            assert_eq!(tail.into_view().to_vec(), b"tail-while-held");
            drop(got);
            server.await.unwrap();
        })
        .unwrap();
}

#[cfg(windows)]
#[test]
fn rio_concurrent_reader_single_rx_slot_read_exactly_larger_than_pool_does_not_deadlock() {
    let runtime = Runtime::builder().build().unwrap();
    runtime
        .scheduler()
        .block_on(|cx| async move {
            configure(&cx, IoConfig::new().net(NetBackend::Rio).rx_slab_pool(65536, 1)).unwrap();

            let mut listener = TcpListener::bind(&cx, localhost_any()).unwrap();
            let addr = listener.local_addr().unwrap();
            let payload: Vec<u8> = (0..(65536 + 1024)).map(|i| u8::try_from((i * 29) % 251).unwrap()).collect();
            let expected = payload.clone();

            let server = cx.scheduler().spawn(move |_| async move {
                let (mut s, _) = listener.accept().await.unwrap();
                s.write(BytesBuf::from_slice(&payload).into_view()).await.unwrap();
                s.write(BytesView::from_static(b"concurrent-tail")).await.unwrap();
                s.shutdown().await.unwrap();
            });

            let client = TcpStream::connect(&cx, addr).await.unwrap();
            let (mut reader, _writer) = client.into_concurrent_reader(1);

            // `read_exactly(slot_size + 1024)` retains the sole 64 KiB RX slot in its
            // accumulating buffer; `RioConcurrentReader` must stage subsequent receives through
            // `private_rx_staging_pool` and copy out instead of self-deadlocking.
            let got = reader.read_exactly(expected.len()).await.unwrap();
            assert_eq!(got.to_vec(), expected);

            // While `got` still retains the sole RX slot, further reads must keep making progress.
            let tail = reader.read_exactly(b"concurrent-tail".len()).await.unwrap();
            assert_eq!(tail.to_vec(), b"concurrent-tail");
            drop(got);
            drop(tail);
            server.await.unwrap();
        })
        .unwrap();
}

#[cfg(windows)]
#[test]
fn rio_single_tx_slot_handles_large_unregistered_write() {
    let runtime = Runtime::builder().build().unwrap();
    runtime
        .scheduler()
        .block_on(|cx| async move {
            // Only 1 TX staging slot of 4 KiB; a 12 KiB unregistered write must flush partial
            // batches cleanly instead of stalling with WouldBlock on chunk 2.
            configure(
                &cx,
                IoConfig::new().net(NetBackend::Rio).rx_slab_pool(4096, 8).tx_slab_pool(4096, 1),
            )
            .unwrap();

            let mut listener = TcpListener::bind(&cx, localhost_any()).unwrap();
            let addr = listener.local_addr().unwrap();
            let payload: Vec<u8> = (0..12 * 1024_usize).map(|i| u8::try_from((i * 19) % 251).unwrap()).collect();
            let expected = payload.clone();

            let server = cx.scheduler().spawn(move |_| async move {
                let (mut s, _) = listener.accept().await.unwrap();
                let got = s.read_exactly(expected.len()).await.unwrap();
                assert_eq!(got.to_vec(), expected);
            });

            let mut client = TcpStream::connect(&cx, addr).await.unwrap();
            client.write(BytesBuf::from_slice(&payload).into_view()).await.unwrap();
            client.shutdown().await.unwrap();
            server.await.unwrap();
        })
        .unwrap();
}

#[cfg(windows)]
#[test]
fn rio_udp_multispan_send_succeeds_with_full_rx_prepost() {
    let runtime = Runtime::builder().build().unwrap();
    runtime
        .scheduler()
        .block_on(|cx| async move {
            // 8 RX slots in `custom_rx` are all consumed by one UDP socket's pre-posted receives,
            // while TX has free staging capacity. Sending a 2-span datagram must coalesce from TX,
            // not RX.
            configure(
                &cx,
                IoConfig::new().net(NetBackend::Rio).rx_slab_pool(4096, 8).tx_slab_pool(4096, 4),
            )
            .unwrap();

            let custom_rx = arty_io::pool::RecvPool::new(PinnedSlabPool::new(4096, 8).unwrap());
            let mut sock = UdpSocket::builder(&cx).recv_pool(custom_rx).bind(localhost_any()).unwrap();
            let addr = sock.local_addr().unwrap();
            let two_span = BytesView::from_views([BytesView::from_static(b"a"), BytesView::from_static(b"b")]);
            assert_eq!(two_span.slices().len(), 2);

            let sent = sock.send_to(two_span, addr).await.unwrap();
            assert_eq!(sent, 2);
            let (pkt, _) = sock.recv_from().await.unwrap();
            assert_eq!(pkt, b"ab");

            // A custom RecvPool with fewer than 8 slots must bind cleanly and receive datagrams.
            let tiny_pool = arty_io::pool::RecvPool::new(PinnedSlabPool::new(4096, 2).unwrap());
            let mut tiny_sock = UdpSocket::builder(&cx).recv_pool(tiny_pool).bind(localhost_any()).unwrap();
            let tiny_addr = tiny_sock.local_addr().unwrap();
            sock.send_to(BytesView::from_static(b"tiny-pool-udp"), tiny_addr).await.unwrap();
            let (tiny_pkt, _) = tiny_sock.recv_from().await.unwrap();
            assert_eq!(tiny_pkt, b"tiny-pool-udp");
        })
        .unwrap();
}

#[cfg(windows)]
#[test]
fn rio_udp_many_idle_sockets_do_not_exhaust_shared_pool_or_starve_recv_from() {
    let runtime = Runtime::builder().build().unwrap();
    runtime
        .scheduler()
        .block_on(|cx| async move {
            // Default 128-slot shared worker RX pool: binding 20 idle UDP sockets (> 16 * 8 = 128
            // and > MAX_REGISTERED_SLABS = 16) must not exhaust the shared RX pool or starve
            // subsequent UDP sockets or TCP streams on the same worker.
            configure(&cx, IoConfig::new().net(NetBackend::Rio)).unwrap();

            let mut idle_sockets = Vec::with_capacity(20);
            for _ in 0..20 {
                idle_sockets.push(UdpSocket::bind(&cx, localhost_any()).unwrap());
            }

            let mut rx = UdpSocket::bind(&cx, localhost_any()).unwrap();
            let mut tx = UdpSocket::bind(&cx, localhost_any()).unwrap();
            let rx_addr = rx.local_addr().unwrap();
            tx.send_to(BytesView::from_static(b"socket-21-ok"), rx_addr).await.unwrap();
            let (pkt, _) = rx.recv_from().await.unwrap();
            assert_eq!(pkt, b"socket-21-ok");

            // TCP on the same worker must also continue working while all 20 idle UDP sockets stay open.
            let mut listener = TcpListener::bind(&cx, localhost_any()).unwrap();
            let tcp_addr = listener.local_addr().unwrap();
            let server = cx.scheduler().spawn(move |_| async move {
                let (mut s, _) = listener.accept().await.unwrap();
                let req = s.read_exactly(12).await.unwrap();
                s.write(req).await.unwrap();
                s.shutdown().await.unwrap();
            });
            let mut client = TcpStream::connect(&cx, tcp_addr).await.unwrap();
            client.write(BytesView::from_static(b"tcp-not-star")).await.unwrap();
            let reply = client.read_exactly(12).await.unwrap();
            assert_eq!(reply, b"tcp-not-star");
            server.await.unwrap();

            drop(idle_sockets);
        })
        .unwrap();
}

#[test]
fn ipv6_auto_tcp_and_udp_roundtrip() {
    let runtime = Runtime::builder().build().unwrap();
    runtime
        .scheduler()
        .block_on(|cx| async move {
            let v6_any = SocketAddr::new(IpAddr::V6(std::net::Ipv6Addr::LOCALHOST), 0);

            let mut listener = TcpListener::bind(&cx, v6_any).unwrap();
            let addr = listener.local_addr().unwrap();
            assert!(addr.is_ipv6());

            let server = cx.scheduler().spawn(move |_| async move {
                let (mut s, peer) = listener.accept().await.unwrap();
                assert!(peer.is_ipv6());
                let req = s.read_exactly(10).await.unwrap();
                s.write(req).await.unwrap();
                s.shutdown().await.unwrap();
            });

            let mut client = TcpStream::connect(&cx, addr).await.unwrap();
            client.write(BytesView::from_static(b"hello-ipv6")).await.unwrap();
            let reply = client.read_exactly(10).await.unwrap();
            assert_eq!(reply, b"hello-ipv6");
            server.await.unwrap();

            let mut udp_rx = UdpSocket::bind(&cx, v6_any).unwrap();
            let mut udp_tx = UdpSocket::bind(&cx, v6_any).unwrap();
            let rx_addr = udp_rx.local_addr().unwrap();
            assert!(rx_addr.is_ipv6());
            let sent = udp_tx.send_to(BytesView::from_static(b"udp-v6"), rx_addr).await.unwrap();
            assert_eq!(sent, 6);
            let (pkt, peer) = udp_rx.recv_from().await.unwrap();
            assert_eq!(pkt, b"udp-v6");
            assert!(peer.is_ipv6());
        })
        .unwrap();
}
