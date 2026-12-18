// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Suite 3: Unified `arty_io` benchmarks head-to-head against Tokio 1.53, `std::net`, and `ox-sdk`:
//! 1. Exact `ox-sdk` `tcp_send_receive_262144` & `tcp_send_receive_1024` (10 MiB TX + 10 MiB RX)
//! 2. Exact `ox-sdk` `tcp_concurrent_read` (100 MiB RX with 1 MiB = 16 x 64 KiB prefetch)
//! 3. TCP Ping-Pong RTT (512 B, 4 KiB, 64 KiB) across unified `arty_io` (IOCP, RIO, Readiness) + Tokio
//! 4. UDP 1 KiB Ping-Pong RTT across unified `arty_io` (IOCP, RIO, Readiness) + Tokio
//! 5. File 16 KiB & 64 KiB across `FileBackend::BlockingPool`, `Iocp` buffered, `Iocp` 4K `DirectIo`, `IoRing` v3
//! 6. Verified Disk (`IoRing` v3) -> Network (`RIO`) Zero-Copy vs IOCP buffered read + send

use std::io::{Read as _, Write as _};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener as StdTcpListener, TcpStream as StdTcpStream};
use std::thread;
use std::time::{Duration, Instant};

use arty::runtime::{Runtime, ThreadPool};
use arty_io::config::{FileBackend, IoConfig, NetBackend, configure};
#[cfg(windows)]
use arty_io::fs::DirectIo;
use arty_io::fs::{File, OpenOptions};
use arty_io::net::{TcpListener, TcpStream, UdpSocket};
use arty_io::pool::PinnedSlabPool;
use bytesbuf::{BytesBuf, BytesView};
use bytesbuf_io::{Read as _, Write as _};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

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

fn is_registered_net(backend: NetBackend) -> bool {
    #[cfg(windows)]
    {
        backend == NetBackend::Rio
    }
    #[cfg(not(windows))]
    {
        let _ = backend;
        false
    }
}

pub(crate) fn run(alloc_label: &str) {
    println!("\n--- [3] Unified arty_io vs Tokio & std::net Benchmarks ({alloc_label}) ---");

    // 3A) Exact ox-sdk `tcp_send_receive_{262144, 1024}` (10 MiB TX + 10 MiB RX)
    println!("\n=== 3A. Exact ox-sdk Workload: tcp_send_receive (10 MiB TX + 10 MiB RX = 20 MiB) ===");
    println!(
        "{:<24} {:>12} {:>12} {:>12} {:>12}",
        "Backend", "256 KiB ms", "256 KiB GB/s", "1 KiB ms", "1 KiB GB/s"
    );
    println!("{}", "-".repeat(76));

    let send_recv_backends: &[(NetBackend, &str, usize)] = &[
        #[cfg(windows)]
        (NetBackend::Iocp, "arty_io (IOCP)", 7),
        #[cfg(windows)]
        (NetBackend::Rio, "arty_io (RIO)", 7),
        #[cfg(target_os = "linux")]
        (NetBackend::Auto, "arty_io (Auto)", 7),
        (NetBackend::Readiness, "arty_io (Readiness)", 5),
    ];
    for &(backend, label, rounds) in send_recv_backends {
        let ms_256k = bench_ox_send_recv_arty(backend, 262_144, rounds);
        let ms_1k = bench_ox_send_recv_arty(backend, 1_024, rounds);
        println!(
            "{label:<24} {:>9.3} ms {:>8.2} GB/s {:>9.3} ms {:>8.2} GB/s",
            ms_256k,
            (20.0 / 1024.0) / (ms_256k / 1000.0),
            ms_1k,
            (20.0 / 1024.0) / (ms_1k / 1000.0),
        );
    }

    let tok_256k = bench_ox_send_recv_tokio(262_144, 7);
    let tok_1k = bench_ox_send_recv_tokio(1_024, 7);
    println!(
        "{:<24} {:>9.3} ms {:>8.2} GB/s {:>9.3} ms {:>8.2} GB/s",
        "Tokio 1.53 (Mio/AFD)",
        tok_256k,
        (20.0 / 1024.0) / (tok_256k / 1000.0),
        tok_1k,
        (20.0 / 1024.0) / (tok_1k / 1000.0),
    );

    let std_256k = bench_ox_send_recv_std(262_144, 7);
    let std_1k = bench_ox_send_recv_std(1_024, 7);
    println!(
        "{:<24} {:>9.3} ms {:>8.2} GB/s {:>9.3} ms {:>8.2} GB/s",
        "std::net::TcpStream",
        std_256k,
        (20.0 / 1024.0) / (std_256k / 1000.0),
        std_1k,
        (20.0 / 1024.0) / (std_1k / 1000.0),
    );

    // 3B) Exact ox-sdk `tcp_concurrent_read` (100 MiB RX, 16 x 64 KiB = 1 MiB prefetch)
    println!("\n=== 3B. Exact ox-sdk Workload: tcp_concurrent_read (100 MiB RX, 16 x 64 KiB prefetch) ===");
    #[cfg(windows)]
    {
        let iocp_cr = bench_ox_concurrent_read_arty(NetBackend::Iocp, 7);
        let rio_cr = bench_ox_concurrent_read_arty(NetBackend::Rio, 7);
        println!(
            "  arty_io (IOCP ConcurrentReader) : {:>7.3} ms  ({:.2} GB/s)",
            iocp_cr,
            (100.0 / 1024.0) / (iocp_cr / 1000.0)
        );
        println!(
            "  arty_io (RIO  ConcurrentReader) : {:>7.3} ms  ({:.2} GB/s)",
            rio_cr,
            (100.0 / 1024.0) / (rio_cr / 1000.0)
        );
    }
    #[cfg(not(windows))]
    {
        let auto_cr = bench_ox_concurrent_read_arty(NetBackend::Auto, 7);
        println!(
            "  arty_io (Auto ConcurrentReader) : {:>7.3} ms  ({:.2} GB/s)",
            auto_cr,
            (100.0 / 1024.0) / (auto_cr / 1000.0)
        );
    }
    let tok_cr = bench_ox_concurrent_read_tokio(7);
    let std_cr = bench_ox_concurrent_read_std(7);
    println!(
        "  Tokio 1.53 (64 KiB read loop)   : {:>7.3} ms  ({:.2} GB/s)",
        tok_cr,
        (100.0 / 1024.0) / (tok_cr / 1000.0)
    );
    println!(
        "  std::net   (64 KiB read loop)   : {:>7.3} ms  ({:.2} GB/s)",
        std_cr,
        (100.0 / 1024.0) / (std_cr / 1000.0)
    );

    // 3C) TCP Ping-Pong RTT across unified arty_io + Tokio
    println!("\n=== 3C. TCP Ping-Pong RTT (512 B, 4 KiB, 64 KiB) ===");
    println!("{:<22} {:>14} {:>14} {:>14}", "Backend", "512 B RTT", "4 KiB RTT", "64 KiB RTT");
    println!("{}", "-".repeat(68));
    let rtt_backends: &[(NetBackend, &str, usize, usize)] = &[
        #[cfg(windows)]
        (NetBackend::Iocp, "arty_io (IOCP)", 3_000, 1_500),
        #[cfg(windows)]
        (NetBackend::Rio, "arty_io (RIO)", 3_000, 1_500),
        #[cfg(target_os = "linux")]
        (NetBackend::Auto, "arty_io (Auto)", 3_000, 1_500),
        (NetBackend::Readiness, "arty_io (Readiness)", 2_000, 1_000),
    ];
    for &(backend, label, iters_small, iters_large) in rtt_backends {
        let r512 = bench_tcp_rtt_arty(backend, 512, iters_small);
        let r4k = bench_tcp_rtt_arty(backend, 4096, iters_small);
        let r64k = bench_tcp_rtt_arty(backend, 65_536, iters_large);
        println!("{label:<22} {r512:>11.2} us {r4k:>11.2} us {r64k:>11.2} us");
    }
    let (t512, t4k, t64k) = (
        bench_tcp_rtt_tokio(512, 3_000),
        bench_tcp_rtt_tokio(4096, 3_000),
        bench_tcp_rtt_tokio(65_536, 1_500),
    );
    println!("{:<22} {t512:>11.2} us {t4k:>11.2} us {t64k:>11.2} us", "Tokio 1.53");

    // 3D) UDP 1 KiB Ping-Pong RTT
    println!("\n=== 3D. UDP 1 KiB Ping-Pong RTT ===");
    #[cfg(windows)]
    {
        println!(
            "  arty_io (IOCP)      : {:>7.2} us/RTT",
            bench_udp_rtt_arty(NetBackend::Iocp, 1024, 3_000)
        );
        println!(
            "  arty_io (RIO)       : {:>7.2} us/RTT (pre-posted RIOReceiveEx + registered SOCKADDR_INET)",
            bench_udp_rtt_arty(NetBackend::Rio, 1024, 3_000)
        );
    }
    #[cfg(target_os = "linux")]
    println!(
        "  arty_io (Auto)      : {:>7.2} us/RTT",
        bench_udp_rtt_arty(NetBackend::Auto, 1024, 3_000)
    );
    println!(
        "  arty_io (Readiness) : {:>7.2} us/RTT",
        bench_udp_rtt_arty(NetBackend::Readiness, 1024, 2_000)
    );
    println!("  Tokio 1.53          : {:>7.2} us/RTT", bench_udp_rtt_tokio(1024, 3_000));

    // 3E) File I/O (16 KiB & 64 KiB) + Disk -> Network
    println!("\n=== 3E. File Read/Write (16 KiB & 64 KiB) ===");
    bench_file_and_disk_to_net();
}

fn bench_ox_send_recv_arty(backend: NetBackend, chunk_size: usize, rounds: usize) -> f64 {
    let runtime = Runtime::builder().thread_pool(ThreadPool::per_processor()).build().unwrap();
    let payload_bytes = vec![111u8; OX_SEND_RECV_PAYLOAD];
    let mut samples = Vec::with_capacity(rounds);

    for round in 0..=rounds {
        let (addr, server_handle) = spawn_std_echo_server(OX_SEND_RECV_PAYLOAD);
        let payload_ref = &payload_bytes;
        let dur = runtime
            .scheduler()
            .block_on(move |cx| async move {
                // On the first round, size the shared slab pool to 512 x 64 KiB (32 MiB) so RIO's
                // entire 10 MiB payload fits zero-copy; subsequent rounds ignore AlreadyExists.
                let _ = configure(&cx, IoConfig::new().net(backend).slab_pool(64 * 1024, 512));

                let stream = TcpStream::builder(&cx).nodelay(true).linger_zero(true).connect(addr).await.unwrap();
                let (mut r, mut w) = stream.into_split();

                let mut to_write = if is_registered_net(backend) {
                    let slab = PinnedSlabPool::for_runtime(&cx).unwrap().unwrap();
                    let num_chunks = OX_SEND_RECV_PAYLOAD / (64 * 1024);
                    let mut views = Vec::with_capacity(num_chunks);
                    for _ in 0..num_chunks {
                        let mut b = BytesBuf::with_capacity_in(64 * 1024, slab.clone());
                        b.put_byte_repeated(111, 64 * 1024);
                        views.push(b.into_view());
                    }
                    BytesView::from_views(views)
                } else {
                    BytesBuf::from_slice(payload_ref).into_view()
                };

                let t0 = Instant::now();
                while !to_write.is_empty() {
                    let c = to_write.range(0..chunk_size.min(to_write.len()));
                    to_write.advance(c.len());
                    w.write(c).await.unwrap();
                }
                let mut rem = OX_SEND_RECV_PAYLOAD;
                while rem > 0 {
                    let b = r.read().await.unwrap();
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

fn bench_ox_send_recv_tokio(chunk_size: usize, rounds: usize) -> f64 {
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
    let payload_bytes = vec![111u8; OX_SEND_RECV_PAYLOAD];
    let mut samples = Vec::with_capacity(rounds);

    for round in 0..=rounds {
        let (addr, server_handle) = spawn_std_echo_server(OX_SEND_RECV_PAYLOAD);
        let payload_ref = &payload_bytes;
        let dur = rt.block_on(async move {
            let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
            stream.set_nodelay(true).unwrap();
            let mut rx_buf = vec![0u8; 64 * 1024];

            let t0 = Instant::now();
            let mut off = 0;
            while off < payload_ref.len() {
                let end = (off + chunk_size).min(payload_ref.len());
                stream.write_all(&payload_ref[off..end]).await.unwrap();
                off = end;
            }
            let mut rem = OX_SEND_RECV_PAYLOAD;
            while rem > 0 {
                let n = stream.read(&mut rx_buf).await.unwrap();
                assert!(n > 0);
                rem -= n;
            }
            t0.elapsed()
        });
        server_handle.join().unwrap();
        if round > 0 {
            samples.push(dur);
        }
    }
    median_ms(&mut samples)
}

fn bench_ox_send_recv_std(chunk_size: usize, rounds: usize) -> f64 {
    let payload_bytes = vec![111u8; OX_SEND_RECV_PAYLOAD];
    let mut samples = Vec::with_capacity(rounds);

    for round in 0..=rounds {
        let (addr, server_handle) = spawn_std_echo_server(OX_SEND_RECV_PAYLOAD);
        let mut stream = StdTcpStream::connect(addr).unwrap();
        stream.set_nodelay(true).unwrap();
        let mut rx_buf = vec![0u8; 64 * 1024];

        let t0 = Instant::now();
        let mut off = 0;
        while off < payload_bytes.len() {
            let end = (off + chunk_size).min(payload_bytes.len());
            stream.write_all(&payload_bytes[off..end]).unwrap();
            off = end;
        }
        let mut rem = OX_SEND_RECV_PAYLOAD;
        while rem > 0 {
            let n = stream.read(&mut rx_buf).unwrap();
            assert!(n > 0);
            rem -= n;
        }
        let dur = t0.elapsed();
        drop(stream);
        server_handle.join().unwrap();
        if round > 0 {
            samples.push(dur);
        }
    }
    median_ms(&mut samples)
}

fn bench_ox_concurrent_read_arty(backend: NetBackend, rounds: usize) -> f64 {
    let runtime = Runtime::builder().thread_pool(ThreadPool::per_processor()).build().unwrap();
    let mut samples = Vec::with_capacity(rounds);
    for round in 0..=rounds {
        let (addr, server_handle) = spawn_std_sender_server(OX_CONCURRENT_PAYLOAD);
        let dur = runtime
            .scheduler()
            .block_on(move |cx| async move {
                let _ = configure(&cx, IoConfig::new().net(backend));
                let stream = TcpStream::builder(&cx).linger_zero(true).connect(addr).await.unwrap();
                let (mut reader, _w) = stream.into_concurrent_reader(16);

                let t0 = Instant::now();
                let mut rem = OX_CONCURRENT_PAYLOAD;
                while rem > 0 {
                    let b = reader.read().await.unwrap();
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

fn bench_ox_concurrent_read_tokio(rounds: usize) -> f64 {
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
    let mut samples = Vec::with_capacity(rounds);
    for round in 0..=rounds {
        let (addr, server_handle) = spawn_std_sender_server(OX_CONCURRENT_PAYLOAD);
        let dur = rt.block_on(async move {
            let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
            let mut buf = vec![0u8; 64 * 1024];
            let t0 = Instant::now();
            let mut rem = OX_CONCURRENT_PAYLOAD;
            while rem > 0 {
                let n = stream.read(&mut buf).await.unwrap();
                assert!(n > 0);
                rem -= n;
            }
            t0.elapsed()
        });
        server_handle.join().unwrap();
        if round > 0 {
            samples.push(dur);
        }
    }
    median_ms(&mut samples)
}

fn bench_ox_concurrent_read_std(rounds: usize) -> f64 {
    let mut samples = Vec::with_capacity(rounds);
    for round in 0..=rounds {
        let (addr, server_handle) = spawn_std_sender_server(OX_CONCURRENT_PAYLOAD);
        let mut stream = StdTcpStream::connect(addr).unwrap();
        let mut buf = vec![0u8; 64 * 1024];
        let t0 = Instant::now();
        let mut rem = OX_CONCURRENT_PAYLOAD;
        while rem > 0 {
            let n = stream.read(&mut buf).unwrap();
            assert!(n > 0);
            rem -= n;
        }
        let dur = t0.elapsed();
        drop(stream);
        server_handle.join().unwrap();
        if round > 0 {
            samples.push(dur);
        }
    }
    median_ms(&mut samples)
}

fn bench_tcp_rtt_arty(backend: NetBackend, size: usize, iters: usize) -> f64 {
    let runtime = Runtime::builder().build().unwrap();
    runtime
        .scheduler()
        .block_on(move |cx| async move {
            configure(&cx, IoConfig::new().net(backend)).unwrap();
            let mut listener = TcpListener::bind(&cx, localhost_any()).unwrap();
            let addr = listener.local_addr().unwrap();
            let server = cx.scheduler().spawn(move |_| async move {
                let (s, _) = listener.accept().await.unwrap();
                s.set_nodelay(true).unwrap();
                let (mut r, mut w) = s.into_split();
                loop {
                    let b = r.read().await.unwrap();
                    if b.is_empty() {
                        break;
                    }
                    w.write(b.into_view()).await.unwrap();
                }
            });
            let mut c = TcpStream::builder(&cx).nodelay(true).connect(addr).await.unwrap();
            let payload = if is_registered_net(backend) {
                let slab = PinnedSlabPool::for_runtime(&cx).unwrap().unwrap();
                let mut pb = BytesBuf::with_capacity_in(size, slab);
                pb.put_byte_repeated(0x5A, size);
                pb.into_view()
            } else {
                BytesBuf::from_slice(&vec![0x5Au8; size]).into_view()
            };
            for _ in 0..100 {
                c.write(payload.clone()).await.unwrap();
                let mut got = 0;
                while got < size {
                    got += c.read().await.unwrap().len();
                }
            }
            let t0 = Instant::now();
            for _ in 0..iters {
                c.write(payload.clone()).await.unwrap();
                let mut got = 0;
                while got < size {
                    got += c.read().await.unwrap().len();
                }
            }
            let us = t0.elapsed().as_nanos() as f64 / iters as f64 / 1000.0;
            drop(c);
            server.await.unwrap();
            us
        })
        .unwrap()
}

fn bench_tcp_rtt_tokio(size: usize, iters: usize) -> f64 {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    rt.block_on(async move {
        let listener = tokio::net::TcpListener::bind(localhost_any()).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            s.set_nodelay(true).unwrap();
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                let n = s.read(&mut buf).await.unwrap();
                if n == 0 {
                    break;
                }
                s.write_all(&buf[..n]).await.unwrap();
            }
        });
        let mut c = tokio::net::TcpStream::connect(addr).await.unwrap();
        c.set_nodelay(true).unwrap();
        let payload = vec![0x5Au8; size];
        let mut rx = vec![0u8; 64 * 1024];
        for _ in 0..100 {
            c.write_all(&payload).await.unwrap();
            let mut got = 0;
            while got < size {
                got += c.read(&mut rx).await.unwrap();
            }
        }
        let t0 = Instant::now();
        for _ in 0..iters {
            c.write_all(&payload).await.unwrap();
            let mut got = 0;
            while got < size {
                got += c.read(&mut rx).await.unwrap();
            }
        }
        let us = t0.elapsed().as_nanos() as f64 / iters as f64 / 1000.0;
        drop(c);
        server.await.unwrap();
        us
    })
}

fn bench_udp_rtt_arty(backend: NetBackend, size: usize, iters: usize) -> f64 {
    let runtime = Runtime::builder().build().unwrap();
    runtime
        .scheduler()
        .block_on(move |cx| async move {
            configure(&cx, IoConfig::new().net(backend)).unwrap();
            let mut a = UdpSocket::bind(&cx, localhost_any()).unwrap();
            let mut b = UdpSocket::bind(&cx, localhost_any()).unwrap();
            let addr_b = b.local_addr().unwrap();
            let payload = if is_registered_net(backend) {
                let slab = PinnedSlabPool::for_runtime(&cx).unwrap().unwrap();
                let mut pb = BytesBuf::with_capacity_in(size, slab);
                pb.put_byte_repeated(0x33, size);
                pb.into_view()
            } else {
                BytesBuf::from_slice(&vec![0x33u8; size]).into_view()
            };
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

fn bench_udp_rtt_tokio(size: usize, iters: usize) -> f64 {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    rt.block_on(async move {
        let a = tokio::net::UdpSocket::bind(localhost_any()).await.unwrap();
        let b = tokio::net::UdpSocket::bind(localhost_any()).await.unwrap();
        let addr_b = b.local_addr().unwrap();
        let payload = vec![0x33u8; size];
        let mut rx_a = vec![0u8; 4096];
        let mut rx_b = vec![0u8; 4096];
        for _ in 0..100 {
            a.send_to(&payload, addr_b).await.unwrap();
            let (n, from) = b.recv_from(&mut rx_b).await.unwrap();
            b.send_to(&rx_b[..n], from).await.unwrap();
            let _ = a.recv_from(&mut rx_a).await.unwrap();
        }
        let t0 = Instant::now();
        for _ in 0..iters {
            a.send_to(&payload, addr_b).await.unwrap();
            let (n, from) = b.recv_from(&mut rx_b).await.unwrap();
            b.send_to(&rx_b[..n], from).await.unwrap();
            let _ = a.recv_from(&mut rx_a).await.unwrap();
        }
        t0.elapsed().as_nanos() as f64 / iters as f64 / 1000.0
    })
}

fn bench_file_and_disk_to_net() {
    let dir = tempfile::tempdir().unwrap();

    for &(size, iters, label) in &[(16 * 1024, 1_000, "16 KiB"), (64 * 1024, 500, "64 KiB")] {
        let p_blk = dir.path().join(format!("blk_{size}.bin"));
        let base = OpenOptions::new().read(true).write(true).create(true).truncate(true);

        // 1) FileBackend::BlockingPool
        let blk_r = Runtime::builder()
            .build()
            .unwrap()
            .scheduler()
            .block_on(move |cx| async move {
                configure(&cx, IoConfig::new().file(FileBackend::BlockingPool)).unwrap();
                let mf = File::open(&cx, &p_blk, base).unwrap();
                mf.write_at(0, BytesBuf::from_slice(&vec![0x11u8; size]).into_view()).await.unwrap();
                let t0 = Instant::now();
                for _ in 0..iters {
                    let (_, b) = mf.read_at_into(0, size, BytesBuf::with_capacity(size)).await.unwrap();
                    std::hint::black_box(b);
                }
                t0.elapsed().as_nanos() as f64 / iters as f64 / 1000.0
            })
            .unwrap();

        println!("  File Read ({label}):");
        println!("    arty_io BlockingPool          : {blk_r:>7.2} us");

        #[cfg(target_os = "linux")]
        {
            let p_auto = dir.path().join(format!("auto_{size}.bin"));
            let auto_r = Runtime::builder()
                .build()
                .unwrap()
                .scheduler()
                .block_on(move |cx| async move {
                    configure(&cx, IoConfig::new().file(FileBackend::Auto)).unwrap();
                    let f = File::open(&cx, &p_auto, base).unwrap();
                    f.write_at(0, BytesBuf::from_slice(&vec![0x22u8; size]).into_view()).await.unwrap();
                    let t0 = Instant::now();
                    for _ in 0..iters {
                        let v = f.read_at(0, size).await.unwrap();
                        std::hint::black_box(v);
                    }
                    t0.elapsed().as_nanos() as f64 / iters as f64 / 1000.0
                })
                .unwrap();
            println!("    arty_io Auto (io_uring)       : {auto_r:>7.2} us");
        }

        #[cfg(windows)]
        {
            let p_iocp_buf = dir.path().join(format!("iocp_buf_{size}.bin"));
            let p_iocp_dma = dir.path().join(format!("iocp_dma_{size}.bin"));
            let p_ioring = dir.path().join(format!("ioring_{size}.bin"));
            let d2n_iters = 500_usize;
            let total_d2n = size * d2n_iters;

            // 2) FileBackend::Iocp buffered + DirectIo 4K DMA + IOCP Disk -> Net
            let (iocp_buf_r, iocp_dma_r, copy_us) = Runtime::builder()
                .build()
                .unwrap()
                .scheduler()
                .block_on(move |cx| async move {
                    configure(&cx, IoConfig::new().net(NetBackend::Iocp).file(FileBackend::Iocp)).unwrap();
                    let bf = File::open(&cx, &p_iocp_buf, base).unwrap();
                    bf.write_at(0, BytesBuf::from_slice(&vec![0x22u8; size]).into_view()).await.unwrap();
                    let t0 = Instant::now();
                    for _ in 0..iters {
                        let (_, b) = bf.read_at_into(0, size, BytesBuf::with_capacity(size)).await.unwrap();
                        std::hint::black_box(b);
                    }
                    let iocp_buf_r = t0.elapsed().as_nanos() as f64 / iters as f64 / 1000.0;

                    let df = File::open(&cx, &p_iocp_dma, base.direct_io(DirectIo::Require)).unwrap();
                    let mut ab = BytesBuf::with_capacity_aligned(size, 4096);
                    ab.put_byte_repeated(0x33, size);
                    df.write_at(0, ab.into_view()).await.unwrap();
                    let dma_iters = (iters / 5).max(50);
                    let t0 = Instant::now();
                    for _ in 0..dma_iters {
                        let (_, b) = df.read_at_into(0, size, BytesBuf::with_capacity_aligned(size, 4096)).await.unwrap();
                        std::hint::black_box(b);
                    }
                    let iocp_dma_r = t0.elapsed().as_nanos() as f64 / dma_iters as f64 / 1000.0;

                    let mut iocp_l = TcpListener::bind(&cx, localhost_any()).unwrap();
                    let iocp_addr = iocp_l.local_addr().unwrap();
                    let iocp_sink = cx.scheduler().spawn(move |_| async move {
                        let (mut s, _) = iocp_l.accept().await.unwrap();
                        let mut got = 0;
                        while got < total_d2n {
                            got += s.read().await.unwrap().len();
                        }
                    });
                    let mut iocp_tx = TcpStream::builder(&cx).nodelay(true).connect(iocp_addr).await.unwrap();
                    let t0 = Instant::now();
                    for _ in 0..d2n_iters {
                        let (_, disk_buf) = bf.read_at_into(0, size, BytesBuf::with_capacity(size)).await.unwrap();
                        iocp_tx.write(disk_buf.into_view()).await.unwrap();
                    }
                    iocp_tx.shutdown().await.unwrap();
                    iocp_sink.await.unwrap();
                    let copy_us = t0.elapsed().as_nanos() as f64 / d2n_iters as f64 / 1000.0;

                    (iocp_buf_r, iocp_dma_r, copy_us)
                })
                .unwrap();

            // 3) FileBackend::IoRing v3 + Disk (IoRing) -> Network (RIO) Zero-Copy
            let (ioring_r, zc_us) = Runtime::builder()
                .build()
                .unwrap()
                .scheduler()
                .block_on(move |cx| async move {
                    configure(&cx, IoConfig::new().net(NetBackend::Rio).file(FileBackend::IoRing)).unwrap();
                    let rf = File::open(&cx, &p_ioring, base).unwrap();
                    rf.write_at(0, BytesBuf::from_slice(&vec![0x44u8; size]).into_view()).await.unwrap();
                    let t0 = Instant::now();
                    for _ in 0..iters {
                        let v = rf.read_at(0, size).await.unwrap();
                        std::hint::black_box(v);
                    }
                    let ioring_r = t0.elapsed().as_nanos() as f64 / iters as f64 / 1000.0;

                    let mut rio_l = TcpListener::bind(&cx, localhost_any()).unwrap();
                    let rio_addr = rio_l.local_addr().unwrap();
                    let rio_sink = cx.scheduler().spawn(move |_| async move {
                        let (mut s, _) = rio_l.accept().await.unwrap();
                        let mut got = 0;
                        while got < total_d2n {
                            got += s.read().await.unwrap().len();
                        }
                    });
                    let mut rio_tx = TcpStream::builder(&cx).nodelay(true).connect(rio_addr).await.unwrap();
                    let t0 = Instant::now();
                    for _ in 0..d2n_iters {
                        let disk_view = rf.read_at(0, size).await.unwrap();
                        rio_tx.write(disk_view).await.unwrap();
                    }
                    rio_tx.shutdown().await.unwrap();
                    rio_sink.await.unwrap();
                    let zc_us = t0.elapsed().as_nanos() as f64 / d2n_iters as f64 / 1000.0;

                    (ioring_r, zc_us)
                })
                .unwrap();

            println!("    arty_io IOCP (buffered)       : {iocp_buf_r:>7.2} us");
            println!("    arty_io IOCP (DirectIo 4K)    : {iocp_dma_r:>7.2} us (direct disk bypasses OS page cache)");
            println!("    arty_io IoRing v3 (Auto)      : {ioring_r:>7.2} us (IORING_REF_REGISTERED shared slab)");
            println!("  Disk -> Network ({label}):");
            println!(
                "    IoRing v3 -> Winsock RIO (0-copy): {zc_us:>7.2} us/chunk ({:.2} GB/s)",
                (size as f64 / 1e9) / (zc_us / 1e6)
            );
            println!(
                "    IOCP buf  -> IOCP TCP            : {copy_us:>7.2} us/chunk ({:.2} GB/s)",
                (size as f64 / 1e9) / (copy_us / 1e6)
            );
        }
    }
}
