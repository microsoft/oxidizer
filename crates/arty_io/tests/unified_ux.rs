// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Comprehensive UX & multi-backend integration tests for unified `arty_io`.

#![allow(clippy::unwrap_used, reason = "integration tests")]

use std::io::ErrorKind;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use arty::runtime::Runtime;
use arty_io::config::{IoConfig, active_backends, configure, registered_io_stats, slab_pool};
use arty_io::fs::{DirectIo, File, FileBackend, OpenOptions};
use arty_io::net::{NetBackend, TcpListener, TcpStream, UdpSocket};
use bytesbuf::{BytesBuf, BytesView};
use bytesbuf_io::dynamic::{DynReadWrite, DynStream};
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
                let buf = stream.read_any().await.unwrap();
                stream.write(buf.into_view()).await.unwrap();
            });
            let mut client = TcpStream::connect(&cx, addr).await.unwrap();
            client.set_nodelay(true).unwrap();
            client.write(BytesView::from_static(b"hello unified arty_io")).await.unwrap();
            let mut reply = Vec::new();
            while reply.len() < 21 {
                let b = client.read_any().await.unwrap();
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

            // 3) File with zero configuration
            let f = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(true)
                .open(&cx, &file_path)
                .unwrap();
            f.write_at(0, BytesView::from_static(b"auto-file-data")).await.unwrap();
            let got = f.read_at_any(0, 14).await.unwrap();
            assert_eq!(got.to_vec(), b"auto-file-data");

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
            let active = configure(
                &cx,
                IoConfig::builder()
                    .net(NetBackend::Rio)
                    .file(FileBackend::Auto)
                    .slab_pool(64 * 1024, 64)
                    .build(),
            )
            .unwrap();
            assert_eq!(active.net, NetBackend::Rio);
            assert!(active.registered_slab_available);
            assert_eq!(active_backends(&cx).unwrap(), active);

            // Second configure() must return AlreadyExists rather than silently ignoring options.
            let dup = configure(&cx, IoConfig::builder().net(NetBackend::Iocp).build());
            assert_eq!(dup.unwrap_err().kind(), ErrorKind::AlreadyExists);

            // Plain default constructors automatically inherit the configured RIO backend!
            let mut listener = TcpListener::bind(&cx, localhost_any()).unwrap();
            assert_eq!(listener.backend(), NetBackend::Rio);
            let addr = listener.local_addr().unwrap();

            let server = cx.scheduler().spawn(move |_| async move {
                let (mut s, _) = listener.accept().await.unwrap();
                assert_eq!(s.backend(), NetBackend::Rio);
                let b = s.read_any().await.unwrap();
                s.write(b.into_view()).await.unwrap();
            });

            let mut client = TcpStream::connect(&cx, addr).await.unwrap();
            assert_eq!(client.backend(), NetBackend::Rio);

            // Allocate payload from shared slab_pool(&cx) -> guaranteed zero-copy RIO send!
            let pool = slab_pool(&cx).unwrap().unwrap();
            let mut tx = BytesBuf::with_capacity_in(64, pool);
            tx.put_slice(b"configured-rio-default");
            client.write(tx.into_view()).await.unwrap();

            let mut rx = Vec::new();
            while rx.len() < 22 {
                rx.extend_from_slice(&client.read_any().await.unwrap().into_view().to_vec());
            }
            assert_eq!(&rx, b"configured-rio-default");
            server.await.unwrap();

            let stats = registered_io_stats(&cx).unwrap();
            assert!(stats.zero_copy_sends >= 2, "expected >= 2 zero-copy RIO sends, got {stats:?}");
            assert_eq!(stats.shadow_copy_sends, 0);
        })
        .unwrap();
}

#[cfg(windows)]
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "exercises IOCP, RIO, Readiness TCP/UDP and IoRing/IOCP/BlockingPool File coexistence in one runtime"
)]
fn multi_backend_coexistence_and_heterogeneous_dyn_streams_in_one_runtime() {
    let runtime = Runtime::builder().build().unwrap();
    let dir = tempfile::tempdir().unwrap();

    runtime
        .scheduler()
        .block_on(|cx| async move {
            // Zero configure() calls! Mix IOCP, RIO, and Readiness (Mio) TCP + UDP + all 3 File backends
            // simultaneously in ONE Arty runtime (IOCP + RIO + IoRing all share ONE primary IOCP port!).
            let mut iocp_listener = TcpListener::builder(&cx).backend(NetBackend::Iocp).bind(localhost_any()).unwrap();
            let mut rio_listener = TcpListener::builder(&cx).backend(NetBackend::Rio).bind(localhost_any()).unwrap();
            let mut mio_listener = TcpListener::builder(&cx)
                .backend(NetBackend::Readiness)
                .bind(localhost_any())
                .unwrap();

            let iocp_addr = iocp_listener.local_addr().unwrap();
            let rio_addr = rio_listener.local_addr().unwrap();
            let mio_addr = mio_listener.local_addr().unwrap();

            let s1 = cx.scheduler().spawn(move |_| async move {
                let (mut s, _) = iocp_listener.accept().await.unwrap();
                let b = s.read_any().await.unwrap();
                s.write(b.into_view()).await.unwrap();
            });
            let s2 = cx.scheduler().spawn(move |_| async move {
                let (mut s, _) = rio_listener.accept().await.unwrap();
                let b = s.read_any().await.unwrap();
                s.write(b.into_view()).await.unwrap();
            });
            let s3 = cx.scheduler().spawn(move |_| async move {
                let (mut s, _) = mio_listener.accept().await.unwrap();
                let b = s.read_any().await.unwrap();
                s.write(b.into_view()).await.unwrap();
            });

            // Cross-backend connections: Readiness -> IOCP, IOCP -> RIO, RIO -> Readiness!
            let c1 = TcpStream::builder(&cx)
                .backend(NetBackend::Readiness)
                .nodelay(true)
                .connect(iocp_addr)
                .await
                .unwrap();
            let c2 = TcpStream::builder(&cx)
                .backend(NetBackend::Iocp)
                .nodelay(true)
                .connect(rio_addr)
                .await
                .unwrap();
            let c3 = TcpStream::builder(&cx)
                .backend(NetBackend::Rio)
                .nodelay(true)
                .connect(mio_addr)
                .await
                .unwrap();

            // Put all 3 distinct backends into ONE heterogeneous `Vec<Box<dyn DynReadWrite>>`!
            let mut streams: Vec<Box<dyn DynReadWrite>> = vec![Box::new(c1), Box::new(c2), Box::new(c3)];
            for (idx, stream) in streams.iter_mut().enumerate() {
                let msg = format!("msg-from-stream-{idx}");
                stream.write(BytesView::copied_from_slice(msg.as_bytes())).await.unwrap();
                let mut got = Vec::new();
                while got.len() < msg.len() {
                    got.extend_from_slice(&stream.read_any().await.unwrap().into_view().to_vec());
                }
                assert_eq!(got, msg.as_bytes());
            }
            drop(streams);
            s1.await.unwrap();
            s2.await.unwrap();
            s3.await.unwrap();

            // Coexisting UDP backends: IOCP UDP talking to RIO pre-posted UDP!
            let mut u_iocp = UdpSocket::builder(&cx).backend(NetBackend::Iocp).bind(localhost_any()).unwrap();
            let mut u_rio = UdpSocket::builder(&cx).backend(NetBackend::Rio).bind(localhost_any()).unwrap();
            u_iocp
                .send_to(BytesView::from_static(b"iocp->rio-udp"), u_rio.local_addr().unwrap())
                .await
                .unwrap();
            let (v, from) = u_rio.recv_from().await.unwrap();
            assert_eq!(from, u_iocp.local_addr().unwrap());
            assert_eq!(v.to_vec(), b"iocp->rio-udp");

            // Coexisting File backends: IoRing + IOCP DirectIo 4K DMA + BlockingPool!
            let p_dma = dir.path().join("dma.bin");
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
            assert_eq!(dma_file.backend(), FileBackend::Iocp);
            let mut ab = BytesBuf::with_capacity_aligned(4096, 4096);
            let pat: Vec<u8> = (0..4096_usize).map(|i| u8::try_from(i % 251).unwrap()).collect();
            ab.put_slice(&pat);
            dma_file.write_at(0, ab.into_view()).await.unwrap();
            let (n, unaligned) = dma_file.read_at(17, 64, BytesBuf::with_capacity(64)).await.unwrap();
            assert_eq!(n, 64);
            assert_eq!(unaligned.into_view().to_vec(), &pat[17..81]);

            let p_blk = dir.path().join("blocking.bin");
            let blk_file = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(true)
                .backend(FileBackend::BlockingPool)
                .open(&cx, &p_blk)
                .unwrap();
            assert_eq!(blk_file.backend(), FileBackend::BlockingPool);
            blk_file.write_at(0, BytesView::from_static(b"blocking-ok")).await.unwrap();
            assert_eq!(blk_file.read_at_any(0, 11).await.unwrap().to_vec(), b"blocking-ok");
        })
        .unwrap();
}

#[cfg(windows)]
#[test]
fn unified_disk_ioring_to_network_rio_zero_copy_and_concurrent_reader() {
    let runtime = Runtime::builder().build().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("disk_to_net_zc.bin");

    runtime
        .scheduler()
        .block_on(|cx| async move {
            // Default File on Windows 11 is IoRing v3 sharing ONE PinnedSlabPool with RIO!
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(true)
                .open(&cx, &path)
                .unwrap();
            assert_eq!(file.backend(), FileBackend::IoRing);

            let pattern: Vec<u8> = (0..16384_usize).map(|i| u8::try_from((i * 19) % 251).unwrap()).collect();
            file.write_at(0, BytesView::copied_from_slice(&pattern)).await.unwrap();

            // `file.read_at_any()` returns a `BytesView` straight from the shared registered slab!
            let disk_view = file.read_at_any(0, 16384).await.unwrap();

            let mut listener = TcpListener::builder(&cx).backend(NetBackend::Rio).bind(localhost_any()).unwrap();
            let addr = listener.local_addr().unwrap();
            let server = cx.scheduler().spawn(move |_| async move {
                let (stream, _) = listener.accept().await.unwrap();
                let (mut reader, _w) = stream.into_concurrent_reader(8);
                // `TcpConcurrentReader` implements `bytesbuf_io::Read` directly!
                let mut got = Vec::with_capacity(16384);
                while got.len() < 16384 {
                    let b = reader.read_any().await.unwrap();
                    assert!(!b.is_empty());
                    got.extend_from_slice(&b.into_view().to_vec());
                }
                got
            });

            let client = TcpStream::builder(&cx).backend(NetBackend::Rio).connect(addr).await.unwrap();
            let mut dyn_client = DynStream::new(client);

            let before = registered_io_stats(&cx).unwrap();
            dyn_client.write(disk_view).await.unwrap();
            let after = registered_io_stats(&cx).unwrap();

            assert_eq!(after.zero_copy_sends, before.zero_copy_sends + 1);
            assert_eq!(after.shadow_copy_sends, before.shadow_copy_sends);
            assert_eq!(server.await.unwrap(), pattern);
        })
        .unwrap();
}

#[cfg(windows)]
#[test]
fn iocp_cancel_io_ex_retains_memory_guard_and_rio_cloned_view_locking() {
    let runtime = Runtime::builder().build().unwrap();
    runtime
        .scheduler()
        .block_on(|cx| async move {
            // 1) Cancellation safety on default IOCP stream
            let mut l_cancel = TcpListener::bind(&cx, localhost_any()).unwrap();
            let a_cancel = l_cancel.local_addr().unwrap();
            let s_cancel = cx.scheduler().spawn(move |_| async move {
                let (_s, _) = l_cancel.accept().await.unwrap();
                std::thread::sleep(std::time::Duration::from_millis(25));
            });
            let mut c_cancel = TcpStream::connect(&cx, a_cancel).await.unwrap();
            {
                let mut fut = std::pin::pin!(c_cancel.read_more_into(BytesBuf::with_capacity(4096)));
                let mut tcx = std::task::Context::from_waker(std::task::Waker::noop());
                assert!(fut.as_mut().poll(&mut tcx).is_pending());
                // Drop pending future -> CancelIoEx while MemoryGuard stays pinned until completion.
            }
            s_cancel.await.unwrap();

            // 2) Concurrent RIO writes on the exact same cloned BytesView (exclusive slot lock + shadow copy)
            let mut l1 = TcpListener::builder(&cx).backend(NetBackend::Rio).bind(localhost_any()).unwrap();
            let mut l2 = TcpListener::builder(&cx).backend(NetBackend::Rio).bind(localhost_any()).unwrap();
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
                    match r.read_next().await {
                        Ok(b) => {
                            if b.is_empty() {
                                break;
                            }
                            got += b.len();
                        }
                        Err(e) => panic!("r1 failed after got={got}/{total}: {e:?}"),
                    }
                }
                got
            });
            let r2 = cx.scheduler().spawn(move |_| async move {
                let (s, _) = l2.accept().await.unwrap();
                let (mut r, _) = s.into_concurrent_reader(8);
                let mut got = 0;
                while got < total {
                    got += r.read_next().await.unwrap().len();
                }
                got
            });

            let mut c1 = TcpStream::builder(&cx).backend(NetBackend::Rio).connect(a1).await.unwrap();
            let mut c2 = TcpStream::builder(&cx).backend(NetBackend::Rio).connect(a2).await.unwrap();
            let pool = slab_pool(&cx).unwrap().unwrap();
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
                        let b = s.read_any().await.unwrap();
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
                        let b = c.read_any().await.unwrap();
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
        let b = stream.read_any().await.unwrap();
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
            // Configure default net backend to Readiness (Mio) and verify default constructors honor it.
            let active = configure(&cx, IoConfig::builder().net(NetBackend::Readiness).build()).unwrap();
            assert_eq!(active.net, NetBackend::Readiness);

            let mut listener = TcpListener::bind(&cx, localhost_any()).unwrap();
            assert_eq!(listener.backend(), NetBackend::Readiness);
            let addr = listener.local_addr().unwrap();

            let server = cx.scheduler().spawn(move |scx| async move {
                let (s, _) = listener.accept().await.unwrap();
                let (mut r, mut w) = s.into_split();
                // Full-duplex split: spawn reader and writer concurrently on separate tasks!
                let (tx, mut rx) = futures::channel::mpsc::unbounded::<BytesView>();
                let writer = scx.scheduler().spawn(move |_| async move {
                    use futures::StreamExt as _;
                    while let Some(v) = rx.next().await {
                        w.write(v).await.unwrap();
                    }
                    let _ = w.shutdown().await;
                });
                loop {
                    let b = r.read_any().await.unwrap();
                    if b.is_empty() {
                        break;
                    }
                    tx.unbounded_send(b.into_view()).unwrap();
                }
                drop(tx);
                writer.await.unwrap();
            });

            // Same generic protocol function works directly on static TcpStream, DynStream, and Box<dyn DynReadWrite>!
            let mut client = TcpStream::connect(&cx, addr).await.unwrap();
            assert_eq!(client.backend(), NetBackend::Readiness);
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
    let runtime = Runtime::builder().build().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let backends: &[FileBackend] = &[
        FileBackend::BlockingPool,
        #[cfg(windows)]
        FileBackend::Iocp,
        #[cfg(windows)]
        FileBackend::IoRing,
    ];

    runtime
        .scheduler()
        .block_on(move |cx| async move {
            for (idx, &backend) in backends.iter().enumerate() {
                let p = dir.path().join(format!("eof_{idx}.bin"));
                let f = OpenOptions::new()
                    .read(true)
                    .write(true)
                    .create(true)
                    .truncate(true)
                    .backend(backend)
                    .open(&cx, &p)
                    .unwrap();
                assert_eq!(f.backend(), backend);

                // Write at offset 10, read partial overlapping EOF, then read strictly past EOF.
                f.write_at(10, BytesView::from_static(b"0123456789")).await.unwrap();
                let mid = f.read_at_any(12, 100).await.unwrap();
                assert_eq!(mid.to_vec(), b"23456789", "backend={backend:?}");

                let eof = f.read_at_any(100, 64).await.unwrap();
                assert!(eof.is_empty(), "past-EOF read should return empty view on {backend:?}");
            }
        })
        .unwrap();
}
