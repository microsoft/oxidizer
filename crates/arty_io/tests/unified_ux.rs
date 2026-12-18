// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! End-to-end UX integration tests for `arty_io`.

#![allow(clippy::unwrap_used, reason = "integration tests")]

use std::io::ErrorKind;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use arty::runtime::Runtime;
use arty_io::config::{FileBackend, IoConfig, NetBackend, configure};
#[cfg(windows)]
use arty_io::fs::DirectIo;
use arty_io::fs::{File, OpenOptions};
use arty_io::net::{TcpListener, TcpStream, UdpSocket};
#[cfg(windows)]
use arty_io::pool::PinnedSlabPool;
#[cfg(windows)]
use bytesbuf::BytesBuf;
use bytesbuf::BytesView;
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
                let buf = stream.read().await.unwrap();
                stream.write(buf.into_view()).await.unwrap();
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
                let b = s.read().await.unwrap();
                s.write(b.into_view()).await.unwrap();
            });

            let mut client = TcpStream::connect(&cx, addr).await.unwrap();

            let pool = PinnedSlabPool::for_runtime(&cx).unwrap().unwrap();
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
                let b = s.read().await.unwrap();
                s.write(b.into_view()).await.unwrap();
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
    let runtime = Runtime::builder().build().unwrap();
    runtime
        .scheduler()
        .block_on(|cx| async move {
            let mut l_cancel = TcpListener::bind(&cx, localhost_any()).unwrap();
            let a_cancel = l_cancel.local_addr().unwrap();
            let s_cancel = cx.scheduler().spawn(move |_| async move {
                let (_s, _) = l_cancel.accept().await.unwrap();
                std::thread::sleep(std::time::Duration::from_millis(25));
            });
            let mut c_cancel = TcpStream::connect(&cx, a_cancel).await.unwrap();
            {
                let mut fut = std::pin::pin!(c_cancel.read_into(BytesBuf::with_capacity(4096)));
                let mut tcx = std::task::Context::from_waker(std::task::Waker::noop());
                assert!(fut.as_mut().poll(&mut tcx).is_pending());
                // Drop pending future -> CancelIoEx while MemoryGuard stays pinned until completion.
            }
            s_cancel.await.unwrap();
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
                while got < total {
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
                while got < total {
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
            let pool = PinnedSlabPool::for_runtime(&cx).unwrap().unwrap();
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
                        let b = s.read().await.unwrap();
                        s.write(b.into_view()).await.unwrap();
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
                    c.write(BytesView::copied_from_slice(&payload)).await.unwrap();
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
    stream.write(BytesView::copied_from_slice(payload)).await.unwrap();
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
                s.write(BytesView::copied_from_slice(&payload)).await.unwrap();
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
