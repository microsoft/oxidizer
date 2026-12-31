// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![expect(missing_docs, reason = "Benchmark code")]

use std::alloc::System;
use std::hint::black_box;
use std::iter;

use alloc_tracker::{Allocator, Session};
use benchmarking::time_sample;
use bytesbuf::{BytesBuf, BytesView};
use criterion::{BatchSize, Criterion, criterion_group, criterion_main};

criterion_group!(benches, entrypoint);
criterion_main!(benches);

#[global_allocator]
static ALLOCATOR: Allocator<System> = Allocator::system();

const TEST_DATA: &[u8] = &[88_u8; 4096];
const MANY_SPANS: usize = 32;

fn entrypoint(c: &mut Criterion) {
    let allocs = Session::new();
    let single_view = BytesBuf::from_slice(TEST_DATA).into_view();
    let many_view = BytesView::from_views(iter::repeat_n(single_view, MANY_SPANS));

    let mut group = c.benchmark_group("BytesBuf");

    let new_allocs = allocs.operation("new");
    group.bench_function("new", |b| {
        b.iter_custom(|iters| {
            let _span = new_allocs.measure_thread().iterations(iters);
            time_sample(iters, BytesBuf::new)
        });
    });

    group.bench_function("with_capacity_put_into_view_4k", |b| {
        b.iter(|| {
            let mut buf = BytesBuf::with_capacity(4096);
            buf.put_slice(black_box(TEST_DATA));
            black_box(buf.into_view())
        });
    });

    group.bench_function("put_slice_u32_le", |b| {
        b.iter_batched_ref(
            || BytesBuf::with_capacity(4096),
            |buf| {
                buf.put_u32_le(black_box(0x1234_5678));
            },
            BatchSize::SmallInput,
        );
    });

    group.bench_function("len_many", |b| {
        b.iter_batched_ref(
            || {
                let mut buf = BytesBuf::new();
                buf.put_bytes(many_view.clone());
                buf
            },
            |buf| black_box(buf.len()),
            BatchSize::SmallInput,
        );
    });

    group.finish();
}
