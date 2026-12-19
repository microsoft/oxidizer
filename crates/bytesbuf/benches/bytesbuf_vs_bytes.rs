// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![expect(missing_docs, reason = "Benchmark code")]

use std::alloc::System;
use std::hint::black_box;

use alloc_tracker::Allocator;
use bytes::{BufMut, BytesMut};
use bytesbuf::BytesBuf;
use criterion::{Criterion, criterion_group, criterion_main};

criterion_group!(benches, entrypoint);
criterion_main!(benches);

#[global_allocator]
static ALLOCATOR: Allocator<System> = Allocator::system();

const PAYLOAD: &[u8] = &[0x5Au8; 4096];

fn entrypoint(c: &mut Criterion) {
    let mut group = c.benchmark_group("bytesbuf_vs_bytes");

    group.bench_function("bytesbuf_4k_alloc_write_freeze_drop", |b| {
        b.iter(|| {
            let mut buf = BytesBuf::with_capacity(4096);
            buf.put_slice(black_box(PAYLOAD));
            black_box(buf.into_view())
        });
    });

    group.bench_function("bytes_mut_4k_alloc_write_freeze_drop", |b| {
        b.iter(|| {
            let mut buf = BytesMut::with_capacity(4096);
            buf.put_slice(black_box(PAYLOAD));
            black_box(buf.freeze())
        });
    });

    group.finish();
}
