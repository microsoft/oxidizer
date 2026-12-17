// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Suite 3: Full Arty I/O benchmarks head-to-head against `ox-sdk`:
//! 1. Exact `ox-sdk` `tcp_send_receive_262144` & `tcp_send_receive_1024` (10 MiB TX + 10 MiB RX)
//! 2. Exact `ox-sdk` `tcp_concurrent_read` (100 MiB RX with 1 MiB = 16 x 64 KiB prefetch)
//! 3. TCP Ping-Pong RTT (512 B, 4 KiB, 64 KiB) across IOCP, RIO, Mio, `io_uring`
//! 4. UDP 1 KiB Ping-Pong RTT across IOCP, RIO (pre-posted), Mio, `io_uring`
//! 5. File 16 KiB & 64 KiB across Mio, IOCP buffered, IOCP `NO_BUFFERING` 4K DMA, Windows 11 `IoRing` v3, `io_uring`
//! 6. Verified Disk (`IoRing` v3) -> Network (`RIO`) Zero-Copy vs IOCP buffered read + send

use std::fs::OpenOptions;
use std::io::{Read as _, Write as _};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener as StdTcpListener};
use std::thread;
use std::time::{Duration, Instant};

use arty::runtime::{Runtime, ThreadPool};
use arty_io_slab::RecvPool;
use arty_iocp::{IocpFile, IocpTcpListener, IocpTcpStream, IocpUdpSocket};
use arty_mio_io::{MioFile, MioTcpListener, MioTcpStream, MioUdpSocket};
use arty_rio::{IoRingEngine, RioContext, RioOptions, RioTcpListener, RioTcpStream, RioUdpSocket};
use arty_uring::{UringContext, UringFile, UringTcpListener, UringTcpStream, UringUdpSocket};
use bytesbuf::{BytesBuf, BytesView};
use bytesbuf_io::{Read as _, Write as _};
use rallocator::pinned::PinnedSlabPool;

const OX_SEND_RECV_PAYLOAD: usize = 10_485_760; // 10 MiB (exact match with ox-sdk!)
const OX_CONCURRENT_PAYLOAD: usize = 104_857_600; // 100 MiB (exact match with ox-sdk!)

fn localhost_any() -> SocketAddr {
    SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)
}

/// Spawns a `std::net` echo server identical to `ox-sdk`'s `run_tcp_test_server_std`
/// for `tcp_send_receive`: receives `total_bytes`, then sends `total_bytes` back.
fn spawn_std_echo_server(total_bytes: usize) -> (SocketAddr, thread::JoinHandle<()>) {
    let listener = StdTcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let _ = stream.set_nodelay(true);
        let mut buf = vec![0u8; 256 * 1024];
        let mut remaining = total_bytes;
        while remaining > 0 {
            let want = remaining.min(buf.len());
            let n = stream.read(&mut buf[..want]).unwrap();
            assert!(n > 0);
            remaining -= n;
        }
        let mut to_send = total_bytes;
        while to_send > 0 {
            let chunk = to_send.min(buf.len());
            stream.write_all(&buf[..chunk]).unwrap();
            to_send -= chunk;
        }
    });
    (addr, handle)
}

/// Spawns a `std::net` zero-filled sender server identical to `ox-sdk`'s
/// `tcp_concurrent_read`: streams `total_bytes` to the client as fast as possible.
fn spawn_std_sender_server(total_bytes: usize) -> (SocketAddr, thread::JoinHandle<()>) {
    let listener = StdTcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let _ = stream.set_nodelay(true);
        let buf = vec![0u8; 256 * 1024];
        let mut remaining = total_bytes;
        while remaining > 0 {
            let chunk = remaining.min(buf.len());
            stream.write_all(&buf[..chunk]).unwrap();
            remaining -= chunk;
        }
    });
    (addr, handle)
}

fn median_ms(samples: &mut [Duration]) -> f64 {
    samples.sort();
    samples[samples.len() / 2].as_secs_f64() * 1000.0
}

pub(crate) fn run(alloc_label: &str) {
    println!("\n--- [3] Arty I/O Stacks Head-to-Head Benchmarks ({alloc_label}) ---");

    // 3A) Exact ox-sdk `tcp_send_receive_{262144, 1024}` (10 MiB TX + 10 MiB RX)
    println!("\n=== 3A. Exact ox-sdk Workload: tcp_send_receive (10 MiB TX + 10 MiB RX = 20 MiB) ===");
    println!("{:<22} {:>14} {:>14} {:>14} {:>14}", "Backend", "256 KiB ms", "256 KiB GB/s", "1 KiB ms", "1 KiB GB/s");
    println!("{}", "-".repeat(82));

    let iocp_256k = bench_ox_send_recv_iocp(262_144, 7);
    let iocp_1k = bench_ox_send_recv_iocp(1_024, 7);
    println!(
        "{:<22} {:>11.3} ms {:>10.2} GB/s {:>11.3} ms {:>10.2} GB/s",
        "Option B: arty_iocp",
        iocp_256k,
        (20.0 / 1024.0) / (iocp_256k / 1000.0),
        iocp_1k,
        (20.0 / 1024.0) / (iocp_1k / 1000.0),
    );

    let rio_256k = bench_ox_send_recv_rio(262_144, 7);
    let rio_1k = bench_ox_send_recv_rio(1_024, 7);
    println!(
        "{:<22} {:>11.3} ms {:>10.2} GB/s {:>11.3} ms {:>10.2} GB/s",
        "Option B: arty_rio",
        rio_256k,
        (20.0 / 1024.0) / (rio_256k / 1000.0),
        rio_1k,
        (20.0 / 1024.0) / (rio_1k / 1000.0),
    );

    let mio_256k = bench_ox_send_recv_mio(262_144, 5);
    let mio_1k = bench_ox_send_recv_mio(1_024, 5);
    println!(
        "{:<22} {:>11.3} ms {:>10.2} GB/s {:>11.3} ms {:>10.2} GB/s",
        "Option B: arty_mio_io",
        mio_256k,
        (20.0 / 1024.0) / (mio_256k / 1000.0),
        mio_1k,
        (20.0 / 1024.0) / (mio_1k / 1000.0),
    );

    // 3B) Exact ox-sdk `tcp_concurrent_read` (100 MiB RX, 16 x 64 KiB = 1 MiB prefetch)
    println!("\n=== 3B. Exact ox-sdk Workload: tcp_concurrent_read (100 MiB RX, 16 x 64 KiB prefetch) ===");
    let iocp_cr = bench_ox_concurrent_read_iocp(7);
    let rio_cr = bench_ox_concurrent_read_rio(7);
    println!(
        "  Option B: arty_iocp (IocpConcurrentReader): {:>7.3} ms  ({:.2} GB/s)",
        iocp_cr,
        (100.0 / 1024.0) / (iocp_cr / 1000.0)
    );
    println!(
        "  Option B: arty_rio  (RioConcurrentReader) : {:>7.3} ms  ({:.2} GB/s)",
        rio_cr,
        (100.0 / 1024.0) / (rio_cr / 1000.0)
    );

    // 3C) TCP Ping-Pong RTT across all 4 backends
    println!("\n=== 3C. TCP Ping-Pong RTT (512 B, 4 KiB, 64 KiB) ===");
    println!("{:<18} {:>14} {:>14} {:>14}", "Backend", "512 B RTT", "4 KiB RTT", "64 KiB RTT");
    println!("{}", "-".repeat(64));
    let (i512, i4k, i64k) = (
        bench_tcp_rtt_iocp(512, 3_000),
        bench_tcp_rtt_iocp(4096, 3_000),
        bench_tcp_rtt_iocp(65_536, 1_500),
    );
    println!("{:<18} {:>11.2} us {:>11.2} us {:>11.2} us", "arty_iocp", i512, i4k, i64k);

    let (r512, r4k, r64k) = (
        bench_tcp_rtt_rio(512, 3_000),
        bench_tcp_rtt_rio(4096, 3_000),
        bench_tcp_rtt_rio(65_536, 1_500),
    );
    println!("{:<18} {:>11.2} us {:>11.2} us {:>11.2} us", "arty_rio", r512, r4k, r64k);

    let (m512, m4k, m64k) = (
        bench_tcp_rtt_mio(512, 2_000),
        bench_tcp_rtt_mio(4096, 2_000),
        bench_tcp_rtt_mio(65_536, 1_000),
    );
    println!("{:<18} {:>11.2} us {:>11.2} us {:>11.2} us", "arty_mio_io", m512, m4k, m64k);

    let (u512, u4k, u64k) = (
        bench_tcp_rtt_uring(512, 1_000),
        bench_tcp_rtt_uring(4096, 1_000),
        bench_tcp_rtt_uring(65_536, 500),
    );
    println!("{:<18} {:>11.2} us {:>11.2} us {:>11.2} us", "arty_uring (emul)", u512, u4k, u64k);

    // 3D) UDP 1 KiB Ping-Pong RTT
    println!("\n=== 3D. UDP 1 KiB Ping-Pong RTT ===");
    println!("  arty_iocp   : {:>7.2} us/RTT", bench_udp_rtt_iocp(1024, 3_000));
    println!("  arty_rio    : {:>7.2} us/RTT (pre-posted RIOReceiveEx + registered SOCKADDR_INET)", bench_udp_rtt_rio(1024, 3_000));
    println!("  arty_mio_io : {:>7.2} us/RTT", bench_udp_rtt_mio(1024, 2_000));
    println!("  arty_uring  : {:>7.2} us/RTT (emulated iowq + PBUF_RING)", bench_udp_rtt_uring(1024, 1_000));

    // 3E) File I/O (16 KiB & 64 KiB) + Verified Disk (IoRing) -> Network (RIO) Zero-Copy
    println!("\n=== 3E. File Read/Write (16 KiB & 64 KiB) + Disk(IoRing) -> Net(RIO) Zero-Copy ===");
    bench_file_and_disk_to_net();
}

fn bench_ox_send_recv_iocp(chunk_size: usize, rounds: usize) -> f64 {
    let runtime = Runtime::builder().thread_pool(ThreadPool::per_processor()).build().unwrap();
    let payload_bytes = vec![111u8; OX_SEND_RECV_PAYLOAD];
    let mut samples = Vec::with_capacity(rounds);

    for round in 0..=rounds {
        let (addr, server_handle) = spawn_std_echo_server(OX_SEND_RECV_PAYLOAD);
        let payload_ref = &payload_bytes;
        let dur = runtime
            .scheduler()
            .block_on(move |cx| async move {
                let pool = RecvPool::new(PinnedSlabPool::new(64 * 1024, 64).unwrap());
                let stream = IocpTcpStream::connect(&cx, addr).await.unwrap().with_recv_pool(pool);
                stream.set_nodelay(true).unwrap();
                let _ = stream.set_linger_zero();
                let (mut r, mut w) = stream.into_split();

                let mut to_write = BytesView::copied_from_slice(payload_ref);
                let t0 = Instant::now();
                while !to_write.is_empty() {
                    let c = to_write.range(0..chunk_size.min(to_write.len()));
                    to_write.advance(c.len());
                    w.write(c).await.unwrap();
                }
                let mut rem = OX_SEND_RECV_PAYLOAD;
                while rem > 0 {
                    let b = r.read_any().await.unwrap();
                    assert!(!b.is_empty());
                    rem -= b.len();
                }
                t0.elapsed()
            })
            .unwrap();
        server_handle.join().unwrap();
        if round > 0 {
            samples.push(dur);
        }
    }
    median_ms(&mut samples)
}

fn bench_ox_send_recv_rio(chunk_size: usize, rounds: usize) -> f64 {
    let runtime = Runtime::builder().thread_pool(ThreadPool::per_processor()).build().unwrap();
    let mut samples = Vec::with_capacity(rounds);

    for round in 0..=rounds {
        let (addr, server_handle) = spawn_std_echo_server(OX_SEND_RECV_PAYLOAD);
        let dur = runtime
            .scheduler()
            .block_on(move |cx| async move {
                let rio_ctx = RioContext::from_task_with_options(
                    &cx,
                    RioOptions {
                        slot_size: 64 * 1024,
                        slot_count: 512, // 32 MiB contiguous slab so full 10 MiB payload fits zero-copy!
                        cq_size: 4096,
                    },
                )
                .unwrap();
                let slab = rio_ctx.slab_pool().unwrap();
                let stream = RioTcpStream::connect_with_context(rio_ctx, addr).await.unwrap();
                stream.set_nodelay(true).unwrap();
                let _ = stream.set_linger_zero();
                let (mut r, mut w) = stream.into_split();

                // Pre-build 10 MiB payload directly inside the RIO-registered PinnedSlabPool (matching ox-sdk!).
                let num_chunks = OX_SEND_RECV_PAYLOAD / (64 * 1024);
                let mut views = Vec::with_capacity(num_chunks);
                for _ in 0..num_chunks {
                    let mut b = BytesBuf::with_capacity_in(64 * 1024, slab.clone());
                    b.put_byte_repeated(111, 64 * 1024);
                    views.push(b.into_view());
                }
                let mut to_write = BytesView::from_views(views);

                let t0 = Instant::now();
                while !to_write.is_empty() {
                    let c = to_write.range(0..chunk_size.min(to_write.len()));
                    to_write.advance(c.len());
                    w.write(c).await.unwrap();
                }
                let mut rem = OX_SEND_RECV_PAYLOAD;
                while rem > 0 {
                    let b = r.read_any().await.unwrap();
                    assert!(!b.is_empty());
                    rem -= b.len();
                }
                t0.elapsed()
            })
            .unwrap();
        server_handle.join().unwrap();
        if round > 0 {
            samples.push(dur);
        }
    }
    median_ms(&mut samples)
}

fn bench_ox_send_recv_mio(chunk_size: usize, rounds: usize) -> f64 {
    let runtime = Runtime::builder().thread_pool(ThreadPool::per_processor()).build().unwrap();
    let payload_bytes = vec![111u8; OX_SEND_RECV_PAYLOAD];
    let mut samples = Vec::with_capacity(rounds);

    for round in 0..=rounds {
        let (addr, server_handle) = spawn_std_echo_server(OX_SEND_RECV_PAYLOAD);
        let payload_ref = &payload_bytes;
        let dur = runtime
            .scheduler()
            .block_on(move |cx| async move {
                let pool = RecvPool::new(PinnedSlabPool::new(64 * 1024, 64).unwrap());
                let stream = MioTcpStream::connect(&cx, addr).await.unwrap().with_recv_pool(pool);
                stream.set_nodelay(true).unwrap();
                let (mut r, mut w) = stream.into_split();

                let mut to_write = BytesView::copied_from_slice(payload_ref);
                let t0 = Instant::now();
                while !to_write.is_empty() {
                    let c = to_write.range(0..chunk_size.min(to_write.len()));
                    to_write.advance(c.len());
                    w.write(c).await.unwrap();
                }
                let mut rem = OX_SEND_RECV_PAYLOAD;
                while rem > 0 {
                    let b = r.read_any().await.unwrap();
                    assert!(!b.is_empty());
                    rem -= b.len();
                }
                t0.elapsed()
            })
            .unwrap();
        server_handle.join().unwrap();
        if round > 0 {
            samples.push(dur);
        }
    }
    median_ms(&mut samples)
}

fn bench_ox_concurrent_read_iocp(rounds: usize) -> f64 {
    let runtime = Runtime::builder().thread_pool(ThreadPool::per_processor()).build().unwrap();
    let mut samples = Vec::with_capacity(rounds);
    for round in 0..=rounds {
        let (addr, server_handle) = spawn_std_sender_server(OX_CONCURRENT_PAYLOAD);
        let dur = runtime
            .scheduler()
            .block_on(move |cx| async move {
                let pool = RecvPool::new(PinnedSlabPool::new(64 * 1024, 64).unwrap());
                let stream = IocpTcpStream::connect(&cx, addr).await.unwrap().with_recv_pool(pool);
                let _ = stream.set_linger_zero();
                let (mut reader, _w) = stream.into_concurrent_reader(16, 64 * 1024);

                let t0 = Instant::now();
                let mut rem = OX_CONCURRENT_PAYLOAD;
                while rem > 0 {
                    let b = reader.read_next().await.unwrap();
                    assert!(!b.is_empty());
                    rem -= b.len();
                }
                t0.elapsed()
            })
            .unwrap();
        server_handle.join().unwrap();
        if round > 0 {
            samples.push(dur);
        }
    }
    median_ms(&mut samples)
}

fn bench_ox_concurrent_read_rio(rounds: usize) -> f64 {
    let runtime = Runtime::builder().thread_pool(ThreadPool::per_processor()).build().unwrap();
    let mut samples = Vec::with_capacity(rounds);
    for round in 0..=rounds {
        let (addr, server_handle) = spawn_std_sender_server(OX_CONCURRENT_PAYLOAD);
        let dur = runtime
            .scheduler()
            .block_on(move |cx| async move {
                let stream = RioTcpStream::connect(&cx, addr).await.unwrap();
                let _ = stream.set_linger_zero();
                let (mut reader, _w) = stream.into_concurrent_reader(16);

                let t0 = Instant::now();
                let mut rem = OX_CONCURRENT_PAYLOAD;
                while rem > 0 {
                    let b = reader.read_next().await.unwrap();
                    assert!(!b.is_empty());
                    rem -= b.len();
                }
                t0.elapsed()
            })
            .unwrap();
        server_handle.join().unwrap();
        if round > 0 {
            samples.push(dur);
        }
    }
    median_ms(&mut samples)
}

fn bench_tcp_rtt_iocp(size: usize, iters: usize) -> f64 {
    let runtime = Runtime::builder().build().unwrap();
    runtime
        .scheduler()
        .block_on(move |cx| async move {
            let pool = RecvPool::new(PinnedSlabPool::new(64 * 1024, 64).unwrap());
            let mut listener = IocpTcpListener::bind(&cx, localhost_any()).unwrap().with_recv_pool(pool.clone());
            let addr = listener.local_addr().unwrap();
            let server = cx.scheduler().spawn(move |_| async move {
                let s = listener.accept().await.unwrap();
                s.set_nodelay(true).unwrap();
                let (mut r, mut w) = s.into_split();
                loop {
                    let b = r.read_any().await.unwrap();
                    if b.is_empty() {
                        break;
                    }
                    w.write(b.into_view()).await.unwrap();
                }
            });
            let mut c = IocpTcpStream::connect(&cx, addr).await.unwrap().with_recv_pool(pool);
            c.set_nodelay(true).unwrap();
            let payload = BytesView::copied_from_slice(&vec![0x5Au8; size]);
            for _ in 0..100 {
                c.write(payload.clone()).await.unwrap();
                let mut got = 0;
                while got < size {
                    got += c.read_any().await.unwrap().len();
                }
            }
            let t0 = Instant::now();
            for _ in 0..iters {
                c.write(payload.clone()).await.unwrap();
                let mut got = 0;
                while got < size {
                    got += c.read_any().await.unwrap().len();
                }
            }
            let us = t0.elapsed().as_nanos() as f64 / iters as f64 / 1000.0;
            drop(c);
            server.await.unwrap();
            us
        })
        .unwrap()
}

fn bench_tcp_rtt_rio(size: usize, iters: usize) -> f64 {
    let runtime = Runtime::builder().build().unwrap();
    runtime
        .scheduler()
        .block_on(move |cx| async move {
            let rio = RioContext::from_task(&cx).unwrap();
            let slab = rio.slab_pool().unwrap();
            let mut listener = RioTcpListener::bind(&cx, localhost_any()).unwrap();
            let addr = listener.local_addr().unwrap();
            let server = cx.scheduler().spawn(move |_| async move {
                let s = listener.accept().await.unwrap();
                s.set_nodelay(true).unwrap();
                let (mut r, mut w) = s.into_split();
                loop {
                    let b = r.read_any().await.unwrap();
                    if b.is_empty() {
                        break;
                    }
                    w.write(b.into_view()).await.unwrap();
                }
            });
            let mut c = RioTcpStream::connect(&cx, addr).await.unwrap();
            c.set_nodelay(true).unwrap();
            let mut pb = BytesBuf::with_capacity_in(size, slab);
            pb.put_byte_repeated(0x5A, size);
            let payload = pb.into_view();
            for _ in 0..100 {
                c.write(payload.clone()).await.unwrap();
                let mut got = 0;
                while got < size {
                    got += c.read_any().await.unwrap().len();
                }
            }
            let t0 = Instant::now();
            for _ in 0..iters {
                c.write(payload.clone()).await.unwrap();
                let mut got = 0;
                while got < size {
                    got += c.read_any().await.unwrap().len();
                }
            }
            let us = t0.elapsed().as_nanos() as f64 / iters as f64 / 1000.0;
            drop(c);
            server.await.unwrap();
            us
        })
        .unwrap()
}

fn bench_tcp_rtt_mio(size: usize, iters: usize) -> f64 {
    let runtime = Runtime::builder().build().unwrap();
    runtime
        .scheduler()
        .block_on(move |cx| async move {
            let pool = RecvPool::new(PinnedSlabPool::new(64 * 1024, 64).unwrap());
            let mut listener = MioTcpListener::bind(&cx, localhost_any()).unwrap().with_recv_pool(pool.clone());
            let addr = listener.local_addr().unwrap();
            let server = cx.scheduler().spawn(move |_| async move {
                let (s, _) = listener.accept().await.unwrap();
                s.set_nodelay(true).unwrap();
                let (mut r, mut w) = s.into_split();
                loop {
                    let b = r.read_any().await.unwrap();
                    if b.is_empty() {
                        break;
                    }
                    w.write(b.into_view()).await.unwrap();
                }
            });
            let mut c = MioTcpStream::connect(&cx, addr).await.unwrap().with_recv_pool(pool);
            c.set_nodelay(true).unwrap();
            let payload = BytesView::copied_from_slice(&vec![0x5Au8; size]);
            for _ in 0..50 {
                c.write(payload.clone()).await.unwrap();
                let mut got = 0;
                while got < size {
                    got += c.read_any().await.unwrap().len();
                }
            }
            let t0 = Instant::now();
            for _ in 0..iters {
                c.write(payload.clone()).await.unwrap();
                let mut got = 0;
                while got < size {
                    got += c.read_any().await.unwrap().len();
                }
            }
            let us = t0.elapsed().as_nanos() as f64 / iters as f64 / 1000.0;
            drop(c);
            server.await.unwrap();
            us
        })
        .unwrap()
}

fn bench_tcp_rtt_uring(size: usize, iters: usize) -> f64 {
    let runtime = Runtime::builder().build().unwrap();
    runtime
        .scheduler()
        .block_on(move |cx| async move {
            let uring = UringContext::from_task(&cx).unwrap();
            let slab = uring.slab_pool().unwrap();
            let listener = UringTcpListener::bind_with_context(&cx, uring.clone(), localhost_any()).unwrap();
            let addr = listener.local_addr().unwrap();
            let server = cx.scheduler().spawn(move |_| async move {
                let (s, _) = listener.accept().await.unwrap();
                s.set_nodelay(true).unwrap();
                loop {
                    let v = s.recv_pbuf_ring().await.unwrap();
                    if v.is_empty() {
                        break;
                    }
                    s.send_zc(v).await.unwrap();
                }
            });
            let mut c = UringTcpStream::connect_with_context(&cx, uring, addr).await.unwrap();
            c.set_nodelay(true).unwrap();
            let mut pb = BytesBuf::with_capacity_in(size, slab);
            pb.put_byte_repeated(0x5A, size);
            let payload = pb.into_view();
            for _ in 0..20 {
                c.write(payload.clone()).await.unwrap();
                let mut got = 0;
                while got < size {
                    got += c.recv_pbuf_ring().await.unwrap().len();
                }
            }
            let t0 = Instant::now();
            for _ in 0..iters {
                c.write(payload.clone()).await.unwrap();
                let mut got = 0;
                while got < size {
                    got += c.recv_pbuf_ring().await.unwrap().len();
                }
            }
            let us = t0.elapsed().as_nanos() as f64 / iters as f64 / 1000.0;
            drop(c);
            server.await.unwrap();
            us
        })
        .unwrap()
}

fn bench_udp_rtt_iocp(size: usize, iters: usize) -> f64 {
    let runtime = Runtime::builder().build().unwrap();
    runtime
        .scheduler()
        .block_on(move |cx| async move {
            let pool = RecvPool::new(PinnedSlabPool::new(4096, 32).unwrap());
            let a = IocpUdpSocket::bind(&cx, localhost_any()).unwrap();
            let b = IocpUdpSocket::bind(&cx, localhost_any()).unwrap();
            let addr_b = b.local_addr().unwrap();
            let payload = BytesView::copied_from_slice(&vec![0x33u8; size]);
            for _ in 0..100 {
                a.send_to(payload.clone(), addr_b).await.unwrap();
                let (v, from) = b.recv_from_pool(&pool).await.unwrap();
                b.send_to(v, from).await.unwrap();
                let _ = a.recv_from_pool(&pool).await.unwrap();
            }
            let t0 = Instant::now();
            for _ in 0..iters {
                a.send_to(payload.clone(), addr_b).await.unwrap();
                let (v, from) = b.recv_from_pool(&pool).await.unwrap();
                b.send_to(v, from).await.unwrap();
                let _ = a.recv_from_pool(&pool).await.unwrap();
            }
            t0.elapsed().as_nanos() as f64 / iters as f64 / 1000.0
        })
        .unwrap()
}

fn bench_udp_rtt_rio(size: usize, iters: usize) -> f64 {
    let runtime = Runtime::builder().build().unwrap();
    runtime
        .scheduler()
        .block_on(move |cx| async move {
            let rio = RioContext::from_task(&cx).unwrap();
            let slab = rio.slab_pool().unwrap();
            let mut a = RioUdpSocket::bind(&cx, localhost_any()).unwrap();
            let mut b = RioUdpSocket::bind(&cx, localhost_any()).unwrap();
            let addr_b = b.local_addr().unwrap();
            let mut pb = BytesBuf::with_capacity_in(size, slab);
            pb.put_byte_repeated(0x33, size);
            let payload = pb.into_view();
            for _ in 0..100 {
                a.send_to(payload.clone(), addr_b).await.unwrap();
                let (v, from) = b.recv_from().await.unwrap();
                b.send_to(v, from).await.unwrap();
                let _ = a.recv_from().await.unwrap();
            }
            let t0 = Instant::now();
            for _ in 0..iters {
                a.send_to(payload.clone(), addr_b).await.unwrap();
                let (v, from) = b.recv_from().await.unwrap();
                b.send_to(v, from).await.unwrap();
                let _ = a.recv_from().await.unwrap();
            }
            t0.elapsed().as_nanos() as f64 / iters as f64 / 1000.0
        })
        .unwrap()
}

fn bench_udp_rtt_mio(size: usize, iters: usize) -> f64 {
    let runtime = Runtime::builder().build().unwrap();
    runtime
        .scheduler()
        .block_on(move |cx| async move {
            let pool = RecvPool::new(PinnedSlabPool::new(4096, 32).unwrap());
            let mut a = MioUdpSocket::bind(&cx, localhost_any()).unwrap();
            let mut b = MioUdpSocket::bind(&cx, localhost_any()).unwrap();
            let addr_b = b.local_addr().unwrap();
            let payload = BytesView::copied_from_slice(&vec![0x33u8; size]);
            for _ in 0..50 {
                a.send_to(payload.clone(), addr_b).await.unwrap();
                let (v, from) = b.recv_from_pool(&pool).await.unwrap();
                b.send_to(v, from).await.unwrap();
                let _ = a.recv_from_pool(&pool).await.unwrap();
            }
            let t0 = Instant::now();
            for _ in 0..iters {
                a.send_to(payload.clone(), addr_b).await.unwrap();
                let (v, from) = b.recv_from_pool(&pool).await.unwrap();
                b.send_to(v, from).await.unwrap();
                let _ = a.recv_from_pool(&pool).await.unwrap();
            }
            t0.elapsed().as_nanos() as f64 / iters as f64 / 1000.0
        })
        .unwrap()
}

fn bench_udp_rtt_uring(size: usize, iters: usize) -> f64 {
    let runtime = Runtime::builder().build().unwrap();
    runtime
        .scheduler()
        .block_on(move |cx| async move {
            let uring = UringContext::from_task(&cx).unwrap();
            let slab = uring.slab_pool().unwrap();
            let a = UringUdpSocket::bind(&cx, localhost_any()).unwrap();
            let b = UringUdpSocket::bind(&cx, localhost_any()).unwrap();
            let addr_b = b.local_addr().unwrap();
            let mut pb = BytesBuf::with_capacity_in(size, slab);
            pb.put_byte_repeated(0x33, size);
            let payload = pb.into_view();
            for _ in 0..20 {
                a.send_to(payload.clone(), addr_b).await.unwrap();
                let (v, from) = b.recv_from_pbuf_ring().await.unwrap();
                b.send_to(v, from).await.unwrap();
                let _ = a.recv_from_pbuf_ring().await.unwrap();
            }
            let t0 = Instant::now();
            for _ in 0..iters {
                a.send_to(payload.clone(), addr_b).await.unwrap();
                let (v, from) = b.recv_from_pbuf_ring().await.unwrap();
                b.send_to(v, from).await.unwrap();
                let _ = a.recv_from_pbuf_ring().await.unwrap();
            }
            t0.elapsed().as_nanos() as f64 / iters as f64 / 1000.0
        })
        .unwrap()
}

fn bench_file_and_disk_to_net() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = Runtime::builder().build().unwrap();

    for &(size, iters, label) in &[(16 * 1024, 1_000, "16 KiB"), (64 * 1024, 500, "64 KiB")] {
        let p_mio = dir.path().join(format!("mio_{size}.bin"));
        let p_iocp_buf = dir.path().join(format!("iocp_buf_{size}.bin"));
        let p_iocp_dma = dir.path().join(format!("iocp_dma_{size}.bin"));
        let p_ioring = dir.path().join(format!("ioring_{size}.bin"));
        let p_uring = dir.path().join(format!("uring_{size}.bin"));

        let (mio_r, iocp_buf_r, iocp_dma_r, ioring_r, uring_r, zc_us, copy_us) = runtime
            .scheduler()
            .block_on(move |cx| async move {
                let mut opts = OpenOptions::new();
                opts.create(true).truncate(true).read(true).write(true);

                // 1) MioFile (spawn_blocking)
                let mf = MioFile::open(&cx, &p_mio, &opts).unwrap();
                mf.write_at(0, BytesView::copied_from_slice(&vec![0x11u8; size])).await.unwrap();
                let t0 = Instant::now();
                for _ in 0..iters {
                    let (_, b) = mf.read_at(0, size, BytesBuf::with_capacity(size)).await.unwrap();
                    std::hint::black_box(b);
                }
                let mio_r = t0.elapsed().as_nanos() as f64 / iters as f64 / 1000.0;

                // 2) IocpFile buffered
                let bf = IocpFile::open(&cx, &p_iocp_buf, true, true, false).unwrap();
                bf.write_at(0, BytesView::copied_from_slice(&vec![0x22u8; size])).await.unwrap();
                let t0 = Instant::now();
                for _ in 0..iters {
                    let (_, b) = bf.read_at(0, size, BytesBuf::with_capacity(size)).await.unwrap();
                    std::hint::black_box(b);
                }
                let iocp_buf_r = t0.elapsed().as_nanos() as f64 / iters as f64 / 1000.0;

                // 3) IocpFile NO_BUFFERING 4 KiB direct DMA
                let df = IocpFile::open(&cx, &p_iocp_dma, true, true, true).unwrap();
                let mut ab = BytesBuf::with_capacity_aligned(size, 4096);
                ab.put_byte_repeated(0x33, size);
                df.write_at(0, ab.into_view()).await.unwrap();
                let dma_iters = (iters / 5).max(50);
                let t0 = Instant::now();
                for _ in 0..dma_iters {
                    let (_, b) = df.read_at(0, size, BytesBuf::with_capacity_aligned(size, 4096)).await.unwrap();
                    std::hint::black_box(b);
                }
                let iocp_dma_r = t0.elapsed().as_nanos() as f64 / dma_iters as f64 / 1000.0;

                // 4) Windows 11 IoRing v3 (shared PinnedSlabPool with RIO!)
                let rio_ctx = RioContext::from_task(&cx).unwrap();
                let shared_slab = rio_ctx.slab_pool().unwrap();
                let ioring = IoRingEngine::new(shared_slab.clone()).unwrap();
                let rf = ioring.open_file(&p_ioring, true, true).unwrap();
                let mut wb = BytesBuf::with_capacity_in(size, shared_slab);
                wb.put_byte_repeated(0x44, size);
                rf.write_view(0, &wb.into_view()).unwrap();
                let t0 = Instant::now();
                for _ in 0..iters {
                    let b = rf.read_into_slab(0, size).unwrap();
                    std::hint::black_box(b);
                }
                let ioring_r = t0.elapsed().as_nanos() as f64 / iters as f64 / 1000.0;

                // 5) UringFile READ_FIXED
                let uring_ctx = UringContext::from_task(&cx).unwrap();
                let u_slab = uring_ctx.slab_pool().unwrap();
                let uf = UringFile::open_with_context(&cx, uring_ctx, &p_uring, &opts).unwrap();
                let mut uwb = BytesBuf::with_capacity_in(size, u_slab.clone());
                uwb.put_byte_repeated(0x55, size);
                uf.write_at(0, uwb.into_view()).await.unwrap();
                let u_iters = (iters / 2).max(100);
                let t0 = Instant::now();
                for _ in 0..u_iters {
                    let (_, b) = uf.read_at(0, size, BytesBuf::with_capacity_in(size, u_slab.clone())).await.unwrap();
                    std::hint::black_box(b);
                }
                let uring_r = t0.elapsed().as_nanos() as f64 / u_iters as f64 / 1000.0;

                // 6) Disk (IoRing v3) -> Network (RIO) ZERO-COPY vs IOCP buffered read -> IOCP send!
                let d2n_iters = 500_usize;
                let mut rio_l = RioTcpListener::bind(&cx, localhost_any()).unwrap();
                let rio_addr = rio_l.local_addr().unwrap();
                let total_d2n = size * d2n_iters;
                let rio_sink = cx.scheduler().spawn(move |_| async move {
                    let mut s = rio_l.accept().await.unwrap();
                    let mut got = 0;
                    while got < total_d2n {
                        got += s.read_any().await.unwrap().len();
                    }
                });
                let mut rio_tx = RioTcpStream::connect(&cx, rio_addr).await.unwrap();
                rio_tx.set_nodelay(true).unwrap();
                let stats_before = rio_ctx.stats().unwrap();
                let t0 = Instant::now();
                for _ in 0..d2n_iters {
                    let disk_buf = rf.read_into_slab(0, size).unwrap();
                    rio_tx.write(disk_buf.into_view()).await.unwrap();
                }
                rio_sink.await.unwrap();
                let zc_us = t0.elapsed().as_nanos() as f64 / d2n_iters as f64 / 1000.0;
                let stats_after = rio_ctx.stats().unwrap();
                assert_eq!(
                    stats_after.shadow_copy_sends, stats_before.shadow_copy_sends,
                    "Disk(IoRing)->Net(RIO) must have ZERO shadow copies!"
                );

                // Compare with IOCP buffered read + IOCP send
                let mut iocp_l = IocpTcpListener::bind(&cx, localhost_any()).unwrap();
                let iocp_addr = iocp_l.local_addr().unwrap();
                let iocp_sink = cx.scheduler().spawn(move |_| async move {
                    let mut s = iocp_l.accept().await.unwrap();
                    let mut got = 0;
                    while got < total_d2n {
                        got += s.read_any().await.unwrap().len();
                    }
                });
                let mut iocp_tx = IocpTcpStream::connect(&cx, iocp_addr).await.unwrap();
                iocp_tx.set_nodelay(true).unwrap();
                let t0 = Instant::now();
                for _ in 0..d2n_iters {
                    let (_, disk_buf) = bf.read_at(0, size, BytesBuf::with_capacity(size)).await.unwrap();
                    iocp_tx.write(disk_buf.into_view()).await.unwrap();
                }
                iocp_sink.await.unwrap();
                let copy_us = t0.elapsed().as_nanos() as f64 / d2n_iters as f64 / 1000.0;

                (mio_r, iocp_buf_r, iocp_dma_r, ioring_r, uring_r, zc_us, copy_us)
            })
            .unwrap();

        println!("  File Read ({label}):");
        println!("    arty_mio_io (blocking)        : {mio_r:>7.2} us");
        println!("    arty_iocp   (buffered)        : {iocp_buf_r:>7.2} us");
        println!("    arty_iocp   (NO_BUFFERING 4K) : {iocp_dma_r:>7.2} us (direct disk bypasses OS page cache)");
        println!("    arty_rio    (Win11 IoRing v3) : {ioring_r:>7.2} us (IORING_REF_REGISTERED shared slab)");
        println!("    arty_uring  (READ_FIXED emul) : {uring_r:>7.2} us");
        println!("  Disk -> Network ({label}):");
        println!("    IoRing v3 -> Winsock RIO (0-copy): {zc_us:>7.2} us/chunk ({:.2} GB/s)", (size as f64 / 1e9) / (zc_us / 1e6));
        println!("    IOCP buf  -> IOCP TCP            : {copy_us:>7.2} us/chunk ({:.2} GB/s)", (size as f64 / 1e9) / (copy_us / 1e6));
    }
}
