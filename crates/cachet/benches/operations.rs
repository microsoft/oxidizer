// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Benchmarks for core cache operations and wrapper overhead.

#![allow(missing_docs, reason = "Benchmark code")]

use std::hint::black_box;
use std::sync::Arc;
use std::time::Instant;

use cachet::{Cache, CacheEntry, CacheTier};
use cachet_memory::InMemoryCache;
use cachet_tier::MockCache;
use criterion::{Bencher, Criterion, criterion_group, criterion_main};
use tick::Clock;
use tokio::runtime::Runtime;
use tracing_subscriber::layer::SubscriberExt;

fn rt() -> Runtime {
    Runtime::new().expect("failed to create runtime")
}

// =============================================================================
// Cache Operations (get hit, get miss, insert)
// =============================================================================

fn bench_cache_operations(c: &mut Criterion) {
    let rt = rt();
    let mut group = c.benchmark_group("cache_operations");

    group.bench_function("get_hit", |b| {
        let cache = Arc::new(InMemoryCache::<String, String>::new());
        rt.block_on(async {
            for i in 0..1000 {
                let _ = cache.insert(format!("key_{i}"), CacheEntry::new(format!("value_{i}"))).await;
            }
        });

        b.iter_custom(|iters| {
            let cache = Arc::clone(&cache);
            rt.block_on(async move {
                let start = Instant::now();
                for i in 0..iters {
                    let key = format!("key_{}", i % 1000);
                    let _ = black_box(cache.get(&key).await);
                }
                start.elapsed()
            })
        });
    });

    group.bench_function("get_miss", |b| {
        let cache = Arc::new(InMemoryCache::<String, String>::new());

        b.iter_custom(|iters| {
            let cache = Arc::clone(&cache);
            rt.block_on(async move {
                let start = Instant::now();
                for i in 0..iters {
                    let key = format!("missing_{i}");
                    let _ = black_box(cache.get(&key).await);
                }
                start.elapsed()
            })
        });
    });

    group.bench_function("insert", |b| {
        let cache = Arc::new(InMemoryCache::<String, String>::new());

        b.iter_custom(|iters| {
            let cache = Arc::clone(&cache);
            rt.block_on(async move {
                let start = Instant::now();
                for i in 0..iters {
                    let _ = cache.insert(format!("key_{i}"), CacheEntry::new(format!("value_{i}"))).await;
                }
                start.elapsed()
            })
        });
    });

    group.finish();
}

// =============================================================================
// Wrapper Overhead (direct vs wrapped vs features)
// =============================================================================

#[expect(clippy::too_many_lines, reason = "benchmark function with multiple related groups")]
fn bench_wrapper_overhead(c: &mut Criterion) {
    let rt = rt();
    let mut group = c.benchmark_group("wrapper_overhead");

    // Baseline: MockCache direct
    group.bench_function("direct", |b| {
        let cache = MockCache::<String, String>::new();
        let key = "key".to_string();

        b.iter_custom(|iters| {
            rt.block_on(async {
                let start = Instant::now();
                for _ in 0..iters {
                    let _ = black_box(cache.get(black_box(&key)).await);
                }
                start.elapsed()
            })
        });
    });

    // Wrapped in Cache builder
    group.bench_function("wrapped", |b| {
        let cache = rt.block_on(async {
            let clock = Clock::new_tokio();
            Cache::builder(clock).storage(MockCache::<String, String>::new()).build()
        });
        let key = "key".to_string();

        b.iter_custom(|iters| {
            rt.block_on(async {
                let start = Instant::now();
                for _ in 0..iters {
                    let _ = black_box(cache.get(black_box(&key)).await);
                }
                start.elapsed()
            })
        });
    });

    // With telemetry
    group.bench_function("with_telemetry", |b| {
        let cache = rt.block_on(async {
            let clock = Clock::new_tokio();
            Cache::builder(clock)
                .storage(MockCache::<String, String>::new())
                .enable_logs()
                .build()
        });
        let key = "key".to_string();

        b.iter_custom(|iters| {
            rt.block_on(async {
                let start = Instant::now();
                for _ in 0..iters {
                    let _ = black_box(cache.get(black_box(&key)).await);
                }
                start.elapsed()
            })
        });
    });

    // With telemetry + active subscriber (measures event formatting/dispatch overhead)
    group.bench_function("with_telemetry_subscriber", |b| {
        let subscriber = tracing_subscriber::registry().with(tracing_subscriber::fmt::layer().with_writer(std::io::sink).with_ansi(false));
        let _guard = tracing::subscriber::set_default(subscriber);

        let cache = rt.block_on(async {
            let clock = Clock::new_tokio();
            Cache::builder(clock)
                .storage(MockCache::<String, String>::new())
                .enable_logs()
                .build()
        });
        let key = "key".to_string();

        b.iter_custom(|iters| {
            rt.block_on(async {
                let start = Instant::now();
                for _ in 0..iters {
                    let _ = black_box(cache.get(black_box(&key)).await);
                }
                start.elapsed()
            })
        });
    });

    // With fallback tier
    group.bench_function("with_fallback", |b| {
        let cache = rt.block_on(async {
            let clock = Clock::new_tokio();
            Cache::builder(clock.clone())
                .storage(MockCache::<String, String>::new())
                .fallback(Cache::builder(clock).storage(MockCache::<String, String>::new()))
                .build()
        });
        let key = "key".to_string();

        b.iter_custom(|iters| {
            rt.block_on(async {
                let start = Instant::now();
                for _ in 0..iters {
                    let _ = black_box(cache.get(black_box(&key)).await);
                }
                start.elapsed()
            })
        });
    });

    // With stampede protection
    group.bench_function("with_stampede_protection", |b| {
        let cache = rt.block_on(async {
            let clock = Clock::new_tokio();
            Cache::builder(clock)
                .storage(MockCache::<String, String>::new())
                .stampede_protection()
                .build()
        });
        let key = "key".to_string();

        b.iter_custom(|iters| {
            rt.block_on(async {
                let start = Instant::now();
                for _ in 0..iters {
                    let _ = black_box(cache.get(black_box(&key)).await);
                }
                start.elapsed()
            })
        });
    });

    // get_or_insert hits without stampede protection, with it for every call, and with it for misses only
    group.bench_function("get_or_insert_hit", |b| {
        let cache = rt.block_on(async { Cache::builder(Clock::new_tokio()).storage(InMemoryCache::new()).build() });
        bench_get_or_insert_hit(b, &rt, &cache);
    });

    group.bench_function("get_or_insert_hit_with_stampede_protection", |b| {
        let cache = rt.block_on(async {
            Cache::builder(Clock::new_tokio())
                .storage(InMemoryCache::new())
                .stampede_protection()
                .build()
        });
        bench_get_or_insert_hit(b, &rt, &cache);
    });

    group.bench_function("get_or_insert_hit_with_stampede_protection_for_misses", |b| {
        let cache = rt.block_on(async {
            Cache::builder(Clock::new_tokio())
                .storage(InMemoryCache::new())
                .stampede_protection_for_misses()
                .build()
        });
        bench_get_or_insert_hit(b, &rt, &cache);
    });

    group.finish();
}

fn bench_get_or_insert_hit(b: &mut Bencher<'_>, rt: &Runtime, cache: &Cache<String, String>) {
    let key = "key".to_string();
    rt.block_on(cache.insert(key.clone(), CacheEntry::new("value".to_string())))
        .expect("InMemoryCache accepts every insert");

    b.iter_custom(|iters| {
        rt.block_on(async {
            let start = Instant::now();
            for _ in 0..iters {
                let _ = black_box(cache.get_or_insert(black_box(&key), || async { String::new() }).await);
            }
            start.elapsed()
        })
    });
}

criterion_group!(benches, bench_cache_operations, bench_wrapper_overhead);
criterion_main!(benches);
