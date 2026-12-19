// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Suite 1: Buffer, allocator, `PinnedSlabPool`, `RecvPool`, `SlabRegistry`,
//! Batch-32 (delayed decommit), cross-thread, and 4-thread contention benchmarks.

use std::alloc::{Allocator, Layout};
use std::hint::black_box;
use std::ptr::NonNull;
use std::sync::{Arc, Barrier, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use arty_io::pool::{PinnedSlabPool, RecvPool};
use bytes::BytesMut;
use bytesbuf::BytesBuf;

struct OwnedSlabSlot {
    pool: PinnedSlabPool,
    ptr: NonNull<u8>,
    layout: Layout,
}

// SAFETY: `ptr` is uniquely owned by `OwnedSlabSlot` and released once via `pool.deallocate`.
unsafe impl Send for OwnedSlabSlot {}

impl Drop for OwnedSlabSlot {
    fn drop(&mut self) {
        // SAFETY: Matches `PinnedSlabPool::allocate(self.layout)`.
        unsafe { self.pool.deallocate(self.ptr, self.layout) };
    }
}

fn acquire_via_raw_owner(pool: &PinnedSlabPool, layout: Layout) -> BytesBuf {
    let mem = pool.allocate(layout).unwrap();
    let ptr = mem.cast::<u8>();
    let len = mem.len();
    let owner = OwnedSlabSlot {
        pool: pool.clone(),
        ptr,
        layout,
    };
    // SAFETY: `owner` exclusively owns `[ptr, ptr + len)` until dropped.
    unsafe { BytesBuf::from_raw_owner_mut(owner, ptr, len) }
}

fn measure_ns<F: FnMut()>(iters: u64, mut f: F) -> f64 {
    let warmup = (iters / 10).max(10);
    for _ in 0..warmup {
        f();
    }
    let mut samples = [0.0_f64; 5];
    for slot in &mut samples {
        let start = Instant::now();
        for _ in 0..iters {
            f();
        }
        *slot = start.elapsed().as_nanos() as f64 / iters as f64;
    }
    samples.sort_by(f64::total_cmp);
    samples[2] // median of 5 rounds
}

pub(crate) fn run(alloc_label: &str) {
    println!("\n--- [1] Buffer & Pool Microbenchmarks ({alloc_label}) ---");

    let sizes: &[(usize, u64, &str)] = &[
        (128, 200_000, "128 B"),
        (1024, 200_000, "1 KiB"),
        (4096, 100_000, "4 KiB"),
        (16 * 1024, 50_000, "16 KiB"),
        (64 * 1024, 30_000, "64 KiB"),
        (256 * 1024, 10_000, "256 KiB"),
        (1024 * 1024, 4_000, "1 MiB"),
    ];

    let slab_64k = PinnedSlabPool::new(64 * 1024, 256).unwrap();
    let recv_64k = RecvPool::new(slab_64k.clone());

    println!(
        "\n{:<10} {:>12} {:>14} {:>14} {:>14} {:>12}",
        "Size", "Buf<Global>", "Buf<Slab64K>", "reserve_in", "RecvPool(Raw)", "BytesMut"
    );
    println!("{}", "-".repeat(80));

    for &(size, iters, name) in sizes {
        let payload = vec![0xA5u8; size];

        let ns_global = measure_ns(iters, || {
            let mut b = BytesBuf::with_capacity(size);
            b.put_slice(&payload);
            let v = b.into_view();
            black_box(v);
        });

        let ns_slab = if size <= 64 * 1024 {
            format!(
                "{:.1} ns",
                measure_ns(iters, || {
                    let mut b = BytesBuf::with_capacity_in(size, slab_64k.clone());
                    b.put_slice(&payload);
                    let v = b.into_view();
                    black_box(v);
                })
            )
        } else {
            "n/a (>64K)".into()
        };

        let ns_reserve_in = if size <= 64 * 1024 {
            format!(
                "{:.1} ns",
                measure_ns(iters, || {
                    let mut b = BytesBuf::new();
                    b.reserve_in(size, &slab_64k);
                    b.put_slice(&payload);
                    let v = b.into_view();
                    black_box(v);
                })
            )
        } else {
            "n/a (>64K)".into()
        };

        let ns_recv = if size <= 64 * 1024 {
            format!(
                "{:.1} ns",
                measure_ns(iters, || {
                    let mut b = recv_64k.try_acquire_buf().unwrap();
                    b.put_slice(&payload);
                    let v = b.into_view();
                    black_box(v);
                })
            )
        } else {
            "n/a (>64K)".into()
        };

        let ns_bytesmut = measure_ns(iters, || {
            let mut b = BytesMut::with_capacity(size);
            b.extend_from_slice(&payload);
            let v = b.freeze();
            black_box(v);
        });

        println!("{name:<10} {ns_global:>9.1} ns {ns_slab:>14} {ns_reserve_in:>14} {ns_recv:>14} {ns_bytesmut:>9.1} ns");
    }

    // Reserve + Drop only (direct apples-to-apples comparison vs ox-sdk `IoMemoryPool/reserve/*`)
    println!("\n--- Reserve + Drop only (vs ox-sdk IoMemoryPool/reserve) ---");
    for &(size, iters, label) in &[(4096, 200_000, "4 KiB"), (65_536, 100_000, "64 KiB"), (1_048_576, 10_000, "1 MiB")] {
        let g = measure_ns(iters, || {
            let b = BytesBuf::with_capacity(size);
            black_box(b);
        });
        let r = if size <= 65_536 {
            let slab_ns = measure_ns(iters, || {
                let b = BytesBuf::with_capacity_in(size, slab_64k.clone());
                black_box(b);
            });
            let rp_ns = measure_ns(iters, || {
                let b = recv_64k.try_acquire_buf().unwrap();
                black_box(b);
            });
            format!("slab={slab_ns:.1} ns, RecvPool(Raw)={rp_ns:.1} ns")
        } else {
            let slab_1m = PinnedSlabPool::new(1024 * 1024, 16).unwrap();
            let rp_1m = RecvPool::new(slab_1m);
            let rp_ns = measure_ns(iters, || {
                let b = rp_1m.try_acquire_buf().unwrap();
                black_box(b);
            });
            format!("RecvPool(1M Raw)={rp_ns:.1} ns")
        };
        println!("  reserve+drop {label:<6}: BytesBuf<Global> = {g:>7.1} ns | registered: {r}");
    }

    // Batch-32 (exercises Snmalloc CommittedCache delayed decommit for large blocks!)
    println!("\n--- Batch-32 (32 live buffers -> freeze -> drop all 32) ---");
    for &(size, rounds, label) in &[
        (4096, 5_000_u64, "32 x 4 KiB"),
        (65_536, 2_000, "32 x 64 KiB"),
        (1_048_576, 150, "32 x 1 MiB"),
    ] {
        let ns_g = measure_ns(rounds, || {
            let mut v = Vec::with_capacity(32);
            for _ in 0..32 {
                let mut b = BytesBuf::with_capacity(size);
                b.put_byte_repeated(0x42, 64);
                v.push(b.into_view());
            }
            black_box(v);
        });
        let ns_bm = measure_ns(rounds, || {
            let mut v = Vec::with_capacity(32);
            for _ in 0..32 {
                let mut b = BytesMut::with_capacity(size);
                b.extend_from_slice(&[0x42; 64]);
                v.push(b.freeze());
            }
            black_box(v);
        });
        println!(
            "  {label:<12}: BytesBuf<Global> = {:>7.1} ns/buf ({:>6.1} us/batch) | BytesMut = {:>7.1} ns/buf",
            ns_g / 32.0,
            ns_g / 1000.0,
            ns_bm / 32.0
        );
    }

    // Cross-thread producer -> consumer drop
    println!("\n--- Cross-thread producer -> consumer drop ---");
    for &(size, count, label) in &[(4096, 100_000_usize, "4 KiB"), (65_536, 50_000, "64 KiB")] {
        let (tx, rx) = mpsc::sync_channel(256);
        let start = Instant::now();
        let consumer = thread::spawn(move || {
            let mut n = 0usize;
            while let Ok(v) = rx.recv() {
                black_box(v);
                n += 1;
            }
            n
        });
        for _ in 0..count {
            let mut b = BytesBuf::with_capacity(size);
            b.put_byte_repeated(1, 64);
            tx.send(b.into_view()).unwrap();
        }
        drop(tx);
        let got = consumer.join().unwrap();
        assert_eq!(got, count);
        let ns = start.elapsed().as_nanos() as f64 / count as f64;
        println!("  cross-thread {label:<6} (Global): {ns:>6.1} ns/buf");
    }

    // 4-thread contention
    println!("\n--- 4-thread concurrent contention (per-thread ns/op) ---");
    for &(size, per_thread, label) in &[(4096, 100_000_usize, "4 KiB Global"), (65_536, 40_000, "64 KiB Global")] {
        let barrier = Arc::new(Barrier::new(4));
        let mut handles = Vec::new();
        for _ in 0..4 {
            let bar = Arc::clone(&barrier);
            handles.push(thread::spawn(move || {
                bar.wait();
                let t0 = Instant::now();
                for _ in 0..per_thread {
                    let mut b = BytesBuf::with_capacity(size);
                    b.put_byte_repeated(7, 64);
                    black_box(b.into_view());
                }
                t0.elapsed()
            }));
        }
        let max_d: Duration = handles.into_iter().map(|h| h.join().unwrap()).max().unwrap();
        let agg_ns = max_d.as_nanos() as f64 / (per_thread * 4) as f64;
        let per_t_ns = max_d.as_nanos() as f64 / per_thread as f64;
        println!("  4T {label:<14}: {per_t_ns:>6.1} ns/op/thread (aggregate {agg_ns:>5.1} ns/op)");
    }
    {
        let per_thread = 100_000_usize;
        let barrier = Arc::new(Barrier::new(4));
        let mut handles = Vec::new();
        for _ in 0..4 {
            let bar = Arc::clone(&barrier);
            let rp = recv_64k.clone();
            handles.push(thread::spawn(move || {
                bar.wait();
                let t0 = Instant::now();
                for _ in 0..per_thread {
                    let mut b = rp.try_acquire_buf().unwrap();
                    b.put_byte_repeated(7, 64);
                    black_box(b.into_view());
                }
                t0.elapsed()
            }));
        }
        let max_d: Duration = handles.into_iter().map(|h| h.join().unwrap()).max().unwrap();
        let agg_ns = max_d.as_nanos() as f64 / (per_thread * 4) as f64;
        let per_t_ns = max_d.as_nanos() as f64 / per_thread as f64;
        println!(
            "  4T {:<14}: {per_t_ns:>6.1} ns/op/thread (aggregate {agg_ns:>5.1} ns/op)",
            "64 KiB RecvPool"
        );
    }

    // Direct comparison: intrusive `RawBlockHeader` (`RecvPool`) vs boxed `from_raw_owner_mut`
    // vs `BytesBuf::with_capacity_in(64K, PinnedSlabPool)` — isolates the exact cost of removing
    // `RawBlockHeader` on both single-threaded and 4-thread contended receive paths.
    println!("\n--- Intrusive RawBlockHeader vs from_raw_owner_mut (64 KiB PinnedSlabPool) ---");
    let layout_64k = Layout::from_size_align(65_536, 64).unwrap();
    let raw_hdr_drop = measure_ns(200_000, || {
        let b = recv_64k.try_acquire_buf().unwrap();
        black_box(b);
    });
    let raw_owner_drop = measure_ns(200_000, || {
        let b = acquire_via_raw_owner(&slab_64k, layout_64k);
        black_box(b);
    });
    let alloc_64k_drop = measure_ns(200_000, || {
        let b = BytesBuf::with_capacity_in(65_536, slab_64k.clone());
        black_box(b);
    });
    let raw_hdr_view = measure_ns(200_000, || {
        let mut b = recv_64k.try_acquire_buf().unwrap();
        b.put_byte_repeated(7, 64);
        black_box(b.into_view());
    });
    let raw_owner_view = measure_ns(200_000, || {
        let mut b = acquire_via_raw_owner(&slab_64k, layout_64k);
        b.put_byte_repeated(7, 64);
        black_box(b.into_view());
    });
    let alloc_64k_view = measure_ns(200_000, || {
        let mut b = BytesBuf::with_capacity_in(65_536, slab_64k.clone());
        b.put_byte_repeated(7, 64);
        black_box(b.into_view());
    });
    println!(
        "  1T acquire+drop          : RecvPool(RawHeader) = {raw_hdr_drop:>6.1} ns | from_raw_owner_mut = {raw_owner_drop:>6.1} ns | with_capacity_in = {alloc_64k_drop:>6.1} ns"
    );
    println!(
        "  1T acquire+64B+view+drop : RecvPool(RawHeader) = {raw_hdr_view:>6.1} ns | from_raw_owner_mut = {raw_owner_view:>6.1} ns | with_capacity_in = {alloc_64k_view:>6.1} ns"
    );
    {
        let per_thread = 100_000_usize;
        let barrier = Arc::new(Barrier::new(4));
        let mut handles = Vec::new();
        for _ in 0..4 {
            let bar = Arc::clone(&barrier);
            let pool = slab_64k.clone();
            handles.push(thread::spawn(move || {
                bar.wait();
                let t0 = Instant::now();
                for _ in 0..per_thread {
                    let mut b = acquire_via_raw_owner(&pool, layout_64k);
                    b.put_byte_repeated(7, 64);
                    black_box(b.into_view());
                }
                t0.elapsed()
            }));
        }
        let max_d: Duration = handles.into_iter().map(|h| h.join().unwrap()).max().unwrap();
        let agg_ns = max_d.as_nanos() as f64 / (per_thread * 4) as f64;
        let per_t_ns = max_d.as_nanos() as f64 / per_thread as f64;
        println!("  4T from_raw_owner_mut    : {per_t_ns:>6.1} ns/op/thread (aggregate {agg_ns:>5.1} ns/op)");
    }
}
