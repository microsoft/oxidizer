// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![expect(missing_docs, reason = "Benchmark code")]

use std::alloc::System;
use std::hint::black_box;
use std::iter;

use alloc_tracker::{Allocator, Session};
use benchmarking::time_sample;
use bytesbuf::BytesView;
use criterion::{BatchSize, Criterion, criterion_group, criterion_main};

criterion_group!(benches, entrypoint);
criterion_main!(benches);

#[global_allocator]
static ALLOCATOR: Allocator<System> = Allocator::system();

const TEST_DATA: &[u8] = &[88_u8; 4096];
const MANY_SPANS: usize = 32;

fn entrypoint(c: &mut Criterion) {
    let allocs = Session::new();
    let single_view = BytesView::copied_from_slice(TEST_DATA);
    let many_view = BytesView::from_views(iter::repeat_n(single_view.clone(), MANY_SPANS));

    let mut group = c.benchmark_group("BytesView");

    let new_allocs = allocs.operation("new");
    group.bench_function("new", |b| {
        b.iter_custom(|iters| {
            let _span = new_allocs.measure_thread().iterations(iters);
            time_sample(iters, BytesView::new)
        });
    });

    group.bench_function("from_static_clone_drop", |b| {
        b.iter(|| {
            let v = BytesView::from_static(TEST_DATA);
            let v2 = v.clone();
            black_box((v, v2))
        });
    });

    group.bench_function("range_single_span", |b| {
        b.iter(|| black_box(single_view.range(64..1024)));
    });

    group.bench_function("get_u32_le_drain", |b| {
        b.iter_batched_ref(
            || many_view.clone(),
            |v| black_box(v.get_u32_le()),
            BatchSize::SmallInput,
        );
    });

    group.finish();
}
