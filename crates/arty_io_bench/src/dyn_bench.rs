// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Suite 2: `dyn Read` / `dyn Write` / `dyn Read + Write` dispatch overhead:
//! - Static generic dispatch vs zero-alloc `DynStream` (`ReusableFutureSlot`)
//!   vs `Box<dyn DynReadWrite>` (`Pin<Box<dyn Future>>`)
//! - Measured both in-memory (zero-syscall) AND over live loopback TCP
//!   through unified `arty_io` (`IOCP`, `RIO`, `Readiness`).

use std::alloc::Allocator;
use std::collections::VecDeque;
use std::hint::black_box;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Instant;

use arty::runtime::Runtime;
use arty_io::config::{IoConfig, NetBackend, configure};
use arty_io::net::{TcpListener, TcpStream};
use arty_io::pool::{PinnedSlabPool, RecvPool};
use bytesbuf::{BytesBuf, BytesView};
use bytesbuf_io::dynamic::{DynReadWrite, DynStream, DynWrite, DynWriter};
use bytesbuf_io::{Read, Write};
use futures::executor::block_on;

/// Minimal zero-syscall in-memory echo stream implementing `bytesbuf_io::{Read, Write}`
/// to isolate pure static vs `DynStream` vs `Box<dyn DynReadWrite>` overhead.
#[derive(Debug, Default)]
struct InMemEcho {
    queue: VecDeque<BytesView>,
}

impl Write for InMemEcho {
    type Error = io::Error;

    async fn write(&mut self, data: BytesView) -> Result<(), Self::Error> {
        self.queue.push_back(data);
        Ok(())
    }
}

impl Read for InMemEcho {
    type Error = io::Error;

    async fn read_at_most_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        len: usize,
        mut into: BytesBuf<A>,
    ) -> Result<(usize, BytesBuf<A>), Self::Error> {
        let Some(mut view) = self.queue.pop_front() else {
            return Ok((0, into));
        };
        let take = view.len().min(len);
        let chunk = view.range(0..take);
        for s in chunk.slices() {
            into.put_slice(s);
        }
        view.advance(take);
        if !view.is_empty() {
            self.queue.push_front(view);
        }
        Ok((take, into))
    }

    async fn read(&mut self) -> Result<BytesBuf, Self::Error> {
        let Some(view) = self.queue.pop_front() else {
            return Ok(BytesBuf::new());
        };
        let mut b = BytesBuf::with_capacity(view.len());
        b.put_bytes(view);
        Ok(b)
    }

    async fn read_into<A: Allocator + Clone + Send + 'static>(&mut self, into: BytesBuf<A>) -> Result<(usize, BytesBuf<A>), Self::Error> {
        self.read_at_most_into(usize::MAX, into).await
    }
}

fn measure_median_ns<F: FnMut()>(iters: u64, mut f: F) -> f64 {
    for _ in 0..(iters / 10).max(100) {
        f();
    }
    let mut samples = [0.0_f64; 5];
    for s in &mut samples {
        let t0 = Instant::now();
        for _ in 0..iters {
            f();
        }
        *s = t0.elapsed().as_nanos() as f64 / iters as f64;
    }
    samples.sort_by(f64::total_cmp);
    samples[2]
}

fn localhost_any() -> SocketAddr {
    SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)
}

async fn bench_tcp_pingpong_generic<S: Read + Write>(stream: &mut S, payload: &BytesView, warmup: usize, iters: usize) -> f64 {
    let msg_len = payload.len();
    for _ in 0..warmup {
        stream.write(payload.clone()).await.unwrap();
        let mut got = 0;
        while got < msg_len {
            let b = stream.read().await.unwrap();
            got += b.len();
        }
    }
    let t0 = Instant::now();
    for _ in 0..iters {
        stream.write(payload.clone()).await.unwrap();
        let mut got = 0;
        while got < msg_len {
            let b = stream.read().await.unwrap();
            got += b.len();
        }
    }
    t0.elapsed().as_nanos() as f64 / iters as f64 / 1000.0 // us / RTT
}

pub(crate) fn run(alloc_label: &str) {
    println!("\n--- [2] dyn Read + Write Dispatch Benchmarks ({alloc_label}) ---");

    let view64 = BytesView::from_static(&[0x55u8; 64]);
    let slab = PinnedSlabPool::new(4096, 32).unwrap();
    let iters = 300_000_u64;

    // 2A) Pure in-memory zero-syscall write + read roundtrip
    let mut s_static = InMemEcho::default();
    let ns_static_any = measure_median_ns(iters, || {
        block_on(async {
            s_static.write(black_box(view64.clone())).await.unwrap();
            let b = s_static.read().await.unwrap();
            black_box(b);
        });
    });

    let mut s_slot = DynStream::new(InMemEcho::default());
    let ns_slot_any = measure_median_ns(iters, || {
        block_on(async {
            s_slot.write(black_box(view64.clone())).await.unwrap();
            let b = s_slot.read().await.unwrap();
            black_box(b);
        });
    });

    let mut s_boxed: Box<dyn DynReadWrite> = Box::new(InMemEcho::default());
    let ns_boxed_any = measure_median_ns(iters, || {
        block_on(async {
            s_boxed.write(black_box(view64.clone())).await.unwrap();
            let b = s_boxed.read().await.unwrap();
            black_box(b);
        });
    });

    // 2B) Pure in-memory write + read_into(BytesBuf<PinnedSlabPool>) — tests swap_allocator cost!
    let ns_static_into = measure_median_ns(iters, || {
        block_on(async {
            s_static.write(black_box(view64.clone())).await.unwrap();
            let buf = BytesBuf::with_capacity_in(64, slab.clone());
            let (n, b) = s_static.read_into(buf).await.unwrap();
            black_box((n, b));
        });
    });

    let ns_slot_into = measure_median_ns(iters, || {
        block_on(async {
            s_slot.write(black_box(view64.clone())).await.unwrap();
            let buf = BytesBuf::with_capacity_in(64, slab.clone());
            let (n, b) = s_slot.read_into(buf).await.unwrap();
            black_box((n, b));
        });
    });

    let ns_boxed_into = measure_median_ns(iters, || {
        block_on(async {
            s_boxed.write(black_box(view64.clone())).await.unwrap();
            let buf = BytesBuf::with_capacity_in(64, slab.clone());
            let (n, b) = s_boxed.read_into(buf).await.unwrap();
            black_box((n, b));
        });
    });

    // 2C) Pure write-only (no BytesBuf allocation inside Echo — pure dispatch + future box cost!)
    let mut null_static = bytesbuf_io::testing::Null::new();
    let ns_w_static = measure_median_ns(iters * 2, || {
        block_on(null_static.write(black_box(view64.clone()))).unwrap();
    });
    let mut null_slot = DynWriter::new(bytesbuf_io::testing::Null::new());
    let ns_w_slot = measure_median_ns(iters * 2, || {
        block_on(null_slot.write(black_box(view64.clone()))).unwrap();
    });
    let mut null_boxed: Box<dyn DynWrite> = Box::new(bytesbuf_io::testing::Null::new());
    let ns_w_boxed = measure_median_ns(iters * 2, || {
        block_on(null_boxed.write(black_box(view64.clone()))).unwrap();
    });

    println!(
        "\n{:<34} {:>12} {:>14} {:>18}",
        "In-memory Microbench (ns/op)", "Static", "DynStream/Slot", "Box<dyn Dyn*>"
    );
    println!("{}", "-".repeat(82));
    println!(
        "{:<34} {:>9.1} ns {:>11.1} ns ({:+.1}) {:>9.1} ns ({:+.1})",
        "Write-only (Null::write 64 B)",
        ns_w_static,
        ns_w_slot,
        ns_w_slot - ns_w_static,
        ns_w_boxed,
        ns_w_boxed - ns_w_static
    );
    println!(
        "{:<34} {:>9.1} ns {:>11.1} ns ({:+.1}) {:>9.1} ns ({:+.1})",
        "Echo write + read (64 B)",
        ns_static_any,
        ns_slot_any,
        ns_slot_any - ns_static_any,
        ns_boxed_any,
        ns_boxed_any - ns_static_any
    );
    println!(
        "{:<34} {:>9.1} ns {:>11.1} ns ({:+.1}) {:>9.1} ns ({:+.1})",
        "Echo write + read_into(Slab)",
        ns_static_into,
        ns_slot_into,
        ns_slot_into - ns_static_into,
        ns_boxed_into,
        ns_boxed_into - ns_static_into
    );

    // 2D) Live Loopback TCP `dyn` overhead across platform backends!
    println!("\n--- Live Loopback TCP Ping-Pong RTT: Static vs DynStream vs Box<dyn DynReadWrite> ---");
    println!(
        "{:<24} {:>12} {:>16} {:>18}",
        "Backend / Size", "Static", "DynStream", "Box<dyn DynRW>"
    );
    println!("{}", "-".repeat(74));

    #[cfg(windows)]
    {
        for &(size, iters, label) in &[(512, 3_000, "IOCP 512 B RTT"), (4096, 3_000, "IOCP 4 KiB RTT")] {
            let (us_s, us_slot, us_box) = run_dyn_tcp(NetBackend::Iocp, size, iters);
            println!(
                "{label:<24} {us_s:>9.2} us {us_slot:>9.2} us ({:+.1}%) {us_box:>9.2} us ({:+.1}%)",
                (us_slot - us_s) / us_s * 100.0,
                (us_box - us_s) / us_s * 100.0
            );
        }

        for &(size, iters, label) in &[(512, 3_000, "RIO  512 B RTT"), (4096, 3_000, "RIO  4 KiB RTT")] {
            let (us_s, us_slot, us_box) = run_dyn_tcp(NetBackend::Rio, size, iters);
            println!(
                "{label:<24} {us_s:>9.2} us {us_slot:>9.2} us ({:+.1}%) {us_box:>9.2} us ({:+.1}%)",
                (us_slot - us_s) / us_s * 100.0,
                (us_box - us_s) / us_s * 100.0
            );
        }
    }

    #[cfg(target_os = "linux")]
    {
        for &(size, iters, label) in &[(512, 3_000, "Auto 512 B RTT"), (4096, 3_000, "Auto 4 KiB RTT")] {
            let (us_s, us_slot, us_box) = run_dyn_tcp(NetBackend::Auto, size, iters);
            println!(
                "{label:<24} {us_s:>9.2} us {us_slot:>9.2} us ({:+.1}%) {us_box:>9.2} us ({:+.1}%)",
                (us_slot - us_s) / us_s * 100.0,
                (us_box - us_s) / us_s * 100.0
            );
        }
    }

    // Readiness (Mio) 4 KiB
    let (us_s, us_slot, us_box) = run_dyn_tcp(NetBackend::Readiness, 4096, 2_000);
    println!(
        "{:<24} {us_s:>9.2} us {us_slot:>9.2} us ({:+.1}%) {us_box:>9.2} us ({:+.1}%)",
        "Readiness 4 KiB RTT",
        (us_slot - us_s) / us_s * 100.0,
        (us_box - us_s) / us_s * 100.0
    );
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

fn run_dyn_tcp(backend: NetBackend, size: usize, iters: usize) -> (f64, f64, f64) {
    let runtime = Runtime::builder().build().unwrap();
    runtime
        .scheduler()
        .block_on(move |cx| async move {
            configure(&cx, IoConfig::new().net(backend)).unwrap();
            let pool = RecvPool::new(PinnedSlabPool::new(16 * 1024, 64).unwrap());
            let mut listener = TcpListener::builder(&cx).recv_pool(pool.clone()).bind(localhost_any()).unwrap();
            let addr = listener.local_addr().unwrap();

            let server = cx.scheduler().spawn(move |_| async move {
                for _ in 0..3 {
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
                }
            });

            let payload = if is_registered_net(backend) {
                let slab = PinnedSlabPool::for_runtime(&cx).unwrap().unwrap();
                let mut pb = BytesBuf::with_capacity_in(size, slab);
                pb.put_byte_repeated(0x7A, size);
                pb.into_view()
            } else {
                BytesBuf::from_slice(&vec![0x7Au8; size]).into_view()
            };

            let mut s1 = TcpStream::builder(&cx)
                .nodelay(true)
                .recv_pool(pool.clone())
                .connect(addr)
                .await
                .unwrap();
            let us_static = bench_tcp_pingpong_generic(&mut s1, &payload, 100, iters).await;
            drop(s1);

            let s2 = TcpStream::builder(&cx)
                .nodelay(true)
                .recv_pool(pool.clone())
                .connect(addr)
                .await
                .unwrap();
            let mut d2 = DynStream::new(s2);
            let us_slot = bench_tcp_pingpong_generic(&mut d2, &payload, 100, iters).await;
            drop(d2);

            let s3 = TcpStream::builder(&cx).nodelay(true).recv_pool(pool).connect(addr).await.unwrap();
            let mut b3: Box<dyn DynReadWrite> = Box::new(s3);
            let us_boxed = bench_tcp_pingpong_generic(&mut b3, &payload, 100, iters).await;
            drop(b3);

            server.await.unwrap();
            (us_static, us_slot, us_boxed)
        })
        .unwrap()
}
