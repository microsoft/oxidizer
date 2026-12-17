// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Suite 2: `dyn Read` / `dyn Write` / `dyn Read + Write` dispatch overhead:
//! - Static generic dispatch vs zero-alloc `DynStream` (`ReusableFutureSlot`)
//!   vs `Box<dyn DynReadWrite>` (`Pin<Box<dyn Future>>`)
//! - Measured both in-memory (zero-syscall) AND over live loopback TCP
//!   (`arty_iocp`, `arty_rio`, `arty_mio_io`).

use std::alloc::Allocator;
use std::collections::VecDeque;
use std::hint::black_box;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Instant;

use arty::runtime::Runtime;
use arty_io_slab::RecvPool;
use arty_iocp::{IocpTcpListener, IocpTcpStream};
use arty_mio_io::{MioTcpListener, MioTcpStream};
use arty_rio::{RioContext, RioTcpListener, RioTcpStream};
use bytesbuf::{BytesBuf, BytesView};
use bytesbuf_io::{DynReadWrite, DynStream, Read, Write};
use futures::executor::block_on;
use rallocator::pinned::PinnedSlabPool;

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

    async fn read_more_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        into: BytesBuf<A>,
    ) -> Result<(usize, BytesBuf<A>), Self::Error> {
        self.read_at_most_into(usize::MAX, into).await
    }

    async fn read_any(&mut self) -> Result<BytesBuf, Self::Error> {
        let Some(view) = self.queue.pop_front() else {
            return Ok(BytesBuf::new());
        };
        let mut b = BytesBuf::with_capacity(view.len());
        b.put_bytes(view);
        Ok(b)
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

async fn bench_tcp_pingpong_generic<S: Read + Write>(
    stream: &mut S,
    payload: &BytesView,
    warmup: usize,
    iters: usize,
) -> f64 {
    let msg_len = payload.len();
    for _ in 0..warmup {
        stream.write(payload.clone()).await.unwrap();
        let mut got = 0;
        while got < msg_len {
            let b = stream.read_any().await.unwrap();
            got += b.len();
        }
    }
    let t0 = Instant::now();
    for _ in 0..iters {
        stream.write(payload.clone()).await.unwrap();
        let mut got = 0;
        while got < msg_len {
            let b = stream.read_any().await.unwrap();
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

    // 2A) Pure in-memory zero-syscall write + read_any roundtrip
    let mut s_static = InMemEcho::default();
    let ns_static_any = measure_median_ns(iters, || {
        block_on(async {
            s_static.write(black_box(view64.clone())).await.unwrap();
            let b = s_static.read_any().await.unwrap();
            black_box(b);
        });
    });

    let mut s_slot = DynStream::new(InMemEcho::default());
    let ns_slot_any = measure_median_ns(iters, || {
        block_on(async {
            s_slot.write(black_box(view64.clone())).await.unwrap();
            let b = s_slot.read_any().await.unwrap();
            black_box(b);
        });
    });

    let mut s_boxed: Box<dyn DynReadWrite> = Box::new(InMemEcho::default());
    let ns_boxed_any = measure_median_ns(iters, || {
        block_on(async {
            s_boxed.write(black_box(view64.clone())).await.unwrap();
            let b = s_boxed.read_any().await.unwrap();
            black_box(b);
        });
    });

    // 2B) Pure in-memory write + read_more_into(BytesBuf<PinnedSlabPool>) — tests swap_allocator cost!
    let ns_static_into = measure_median_ns(iters, || {
        block_on(async {
            s_static.write(black_box(view64.clone())).await.unwrap();
            let buf = BytesBuf::with_capacity_in(64, slab.clone());
            let (n, b) = s_static.read_more_into(buf).await.unwrap();
            black_box((n, b));
        });
    });

    let ns_slot_into = measure_median_ns(iters, || {
        block_on(async {
            s_slot.write(black_box(view64.clone())).await.unwrap();
            let buf = BytesBuf::with_capacity_in(64, slab.clone());
            let (n, b) = s_slot.read_more_into(buf).await.unwrap();
            black_box((n, b));
        });
    });

    let ns_boxed_into = measure_median_ns(iters, || {
        block_on(async {
            s_boxed.write(black_box(view64.clone())).await.unwrap();
            let buf = BytesBuf::with_capacity_in(64, slab.clone());
            let (n, b) = s_boxed.read_more_into(buf).await.unwrap();
            black_box((n, b));
        });
    });

    // 2C) Pure write-only (no BytesBuf allocation inside Echo — pure dispatch + future box cost!)
    let mut null_static = bytesbuf_io::testing::Null::new();
    let ns_w_static = measure_median_ns(iters * 2, || {
        block_on(null_static.write(black_box(view64.clone()))).unwrap();
    });
    let mut null_slot = bytesbuf_io::DynWriter::new(bytesbuf_io::testing::Null::new());
    let ns_w_slot = measure_median_ns(iters * 2, || {
        block_on(null_slot.write(black_box(view64.clone()))).unwrap();
    });
    let mut null_boxed: Box<dyn bytesbuf_io::DynWrite> = Box::new(bytesbuf_io::testing::Null::new());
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
        "Echo write + read_any (64 B)",
        ns_static_any,
        ns_slot_any,
        ns_slot_any - ns_static_any,
        ns_boxed_any,
        ns_boxed_any - ns_static_any
    );
    println!(
        "{:<34} {:>9.1} ns {:>11.1} ns ({:+.1}) {:>9.1} ns ({:+.1})",
        "Echo write + read_more_into(Slab)",
        ns_static_into,
        ns_slot_into,
        ns_slot_into - ns_static_into,
        ns_boxed_into,
        ns_boxed_into - ns_static_into
    );

    // 2D) Live Loopback TCP `dyn` overhead across IOCP, RIO, and Mio!
    println!("\n--- Live Loopback TCP Ping-Pong RTT: Static vs DynStream vs Box<dyn DynReadWrite> ---");
    println!(
        "{:<24} {:>12} {:>16} {:>18}",
        "Backend / Size", "Static", "DynStream", "Box<dyn DynRW>"
    );
    println!("{}", "-".repeat(74));

    // IOCP 512 B & 4 KiB
    for &(size, iters, label) in &[(512, 3_000, "IOCP 512 B RTT"), (4096, 3_000, "IOCP 4 KiB RTT")] {
        let (us_s, us_slot, us_box) = run_iocp_dyn_tcp(size, iters);
        println!(
            "{label:<24} {us_s:>9.2} us {us_slot:>9.2} us ({:+.1}%) {us_box:>9.2} us ({:+.1}%)",
            (us_slot - us_s) / us_s * 100.0,
            (us_box - us_s) / us_s * 100.0
        );
    }

    // RIO 512 B & 4 KiB
    for &(size, iters, label) in &[(512, 3_000, "RIO  512 B RTT"), (4096, 3_000, "RIO  4 KiB RTT")] {
        let (us_s, us_slot, us_box) = run_rio_dyn_tcp(size, iters);
        println!(
            "{label:<24} {us_s:>9.2} us {us_slot:>9.2} us ({:+.1}%) {us_box:>9.2} us ({:+.1}%)",
            (us_slot - us_s) / us_s * 100.0,
            (us_box - us_s) / us_s * 100.0
        );
    }

    // Mio 4 KiB
    let (us_s, us_slot, us_box) = run_mio_dyn_tcp(4096, 2_000);
    println!(
        "{:<24} {us_s:>9.2} us {us_slot:>9.2} us ({:+.1}%) {us_box:>9.2} us ({:+.1}%)",
        "Mio  4 KiB RTT",
        (us_slot - us_s) / us_s * 100.0,
        (us_box - us_s) / us_s * 100.0
    );
}

fn run_iocp_dyn_tcp(size: usize, iters: usize) -> (f64, f64, f64) {
    let runtime = Runtime::builder().build().unwrap();
    runtime
        .scheduler()
        .block_on(move |cx| async move {
            let pool = RecvPool::new(PinnedSlabPool::new(16 * 1024, 64).unwrap());
            let mut listener = IocpTcpListener::bind(&cx, localhost_any()).unwrap().with_recv_pool(pool.clone());
            let addr = listener.local_addr().unwrap();

            let server = cx.scheduler().spawn(move |_| async move {
                for _ in 0..3 {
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
                }
            });

            let payload = BytesView::copied_from_slice(&vec![0x7Au8; size]);

            let mut s1 = IocpTcpStream::connect(&cx, addr).await.unwrap().with_recv_pool(pool.clone());
            s1.set_nodelay(true).unwrap();
            let us_static = bench_tcp_pingpong_generic(&mut s1, &payload, 200, iters).await;
            drop(s1);

            let s2 = IocpTcpStream::connect(&cx, addr).await.unwrap().with_recv_pool(pool.clone());
            s2.set_nodelay(true).unwrap();
            let mut d2 = DynStream::new(s2);
            let us_slot = bench_tcp_pingpong_generic(&mut d2, &payload, 200, iters).await;
            drop(d2);

            let s3 = IocpTcpStream::connect(&cx, addr).await.unwrap().with_recv_pool(pool);
            s3.set_nodelay(true).unwrap();
            let mut b3: Box<dyn DynReadWrite> = Box::new(s3);
            let us_boxed = bench_tcp_pingpong_generic(&mut b3, &payload, 200, iters).await;
            drop(b3);

            server.await.unwrap();
            (us_static, us_slot, us_boxed)
        })
        .unwrap()
}

fn run_rio_dyn_tcp(size: usize, iters: usize) -> (f64, f64, f64) {
    let runtime = Runtime::builder().build().unwrap();
    runtime
        .scheduler()
        .block_on(move |cx| async move {
            let rio_ctx = RioContext::from_task(&cx).unwrap();
            let slab = rio_ctx.slab_pool().unwrap();
            let mut listener = RioTcpListener::bind(&cx, localhost_any()).unwrap();
            let addr = listener.local_addr().unwrap();

            let server = cx.scheduler().spawn(move |_| async move {
                for _ in 0..3 {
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
                }
            });

            let mut pbuf = BytesBuf::with_capacity_in(size, slab);
            pbuf.put_byte_repeated(0x7A, size);
            let payload = pbuf.into_view();

            let mut s1 = RioTcpStream::connect(&cx, addr).await.unwrap();
            s1.set_nodelay(true).unwrap();
            let us_static = bench_tcp_pingpong_generic(&mut s1, &payload, 200, iters).await;
            drop(s1);

            let s2 = RioTcpStream::connect(&cx, addr).await.unwrap();
            s2.set_nodelay(true).unwrap();
            let mut d2 = DynStream::new(s2);
            let us_slot = bench_tcp_pingpong_generic(&mut d2, &payload, 200, iters).await;
            drop(d2);

            let s3 = RioTcpStream::connect(&cx, addr).await.unwrap();
            s3.set_nodelay(true).unwrap();
            let mut b3: Box<dyn DynReadWrite> = Box::new(s3);
            let us_boxed = bench_tcp_pingpong_generic(&mut b3, &payload, 200, iters).await;
            drop(b3);

            server.await.unwrap();
            (us_static, us_slot, us_boxed)
        })
        .unwrap()
}

fn run_mio_dyn_tcp(size: usize, iters: usize) -> (f64, f64, f64) {
    let runtime = Runtime::builder().build().unwrap();
    runtime
        .scheduler()
        .block_on(move |cx| async move {
            let pool = RecvPool::new(PinnedSlabPool::new(16 * 1024, 64).unwrap());
            let mut listener = MioTcpListener::bind(&cx, localhost_any()).unwrap().with_recv_pool(pool.clone());
            let addr = listener.local_addr().unwrap();

            let server = cx.scheduler().spawn(move |_| async move {
                for _ in 0..3 {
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
                }
            });

            let payload = BytesView::copied_from_slice(&vec![0x7Au8; size]);

            let mut s1 = MioTcpStream::connect(&cx, addr).await.unwrap().with_recv_pool(pool.clone());
            s1.set_nodelay(true).unwrap();
            let us_static = bench_tcp_pingpong_generic(&mut s1, &payload, 100, iters).await;
            drop(s1);

            let s2 = MioTcpStream::connect(&cx, addr).await.unwrap().with_recv_pool(pool.clone());
            s2.set_nodelay(true).unwrap();
            let mut d2 = DynStream::new(s2);
            let us_slot = bench_tcp_pingpong_generic(&mut d2, &payload, 100, iters).await;
            drop(d2);

            let s3 = MioTcpStream::connect(&cx, addr).await.unwrap().with_recv_pool(pool);
            s3.set_nodelay(true).unwrap();
            let mut b3: Box<dyn DynReadWrite> = Box::new(s3);
            let us_boxed = bench_tcp_pingpong_generic(&mut b3, &payload, 100, iters).await;
            drop(b3);

            server.await.unwrap();
            (us_static, us_slot, us_boxed)
        })
        .unwrap()
}
