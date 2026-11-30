// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![expect(missing_docs, reason = "Benchmark code")]

use std::alloc::System;
use std::hint::black_box;
use std::iter;
use std::num::NonZero;

use alloc_tracker::{Allocator, Session};
use benchmarking::{time_sample, time_sample_with_inputs};
use bytes::Bytes;
use bytesbuf::BytesView;
use bytesbuf::mem::BlockSize;
use bytesbuf::mem::testing::FixedBlockMemory;
use criterion::{BatchSize, Criterion, criterion_group, criterion_main};
use new_zealand::nz;

criterion_group!(benches, entrypoint);
criterion_main!(benches);

#[global_allocator]
static ALLOCATOR: Allocator<System> = Allocator::system();

// The test data is "HTTP request sized". Ultimately, we expect most operations to be zero-copy,
// so the size of the test data should not matter much, unless we try reading it all at once.
const TEST_SPAN_SIZE: NonZero<BlockSize> = nz!(12345);
const TEST_DATA: &[u8] = &[88_u8; TEST_SPAN_SIZE.get() as usize];

const MAX_INLINE_SPANS: usize = bytesbuf::MAX_INLINE_SPANS;
// This should be more than MAX_INLINE_SPANS.
const MANY_SPANS: usize = 32;

#[expect(clippy::too_many_lines, reason = "Is fine - lots of benchmarks to do!")]
fn entrypoint(c: &mut Criterion) {
    let allocs = Session::new();

    let memory = FixedBlockMemory::new(TEST_SPAN_SIZE);

    let test_data_as_view = BytesView::copied_from_slice(TEST_DATA, &memory);

    let max_inline = iter::repeat_n(test_data_as_view.clone(), MAX_INLINE_SPANS).collect::<Vec<_>>();

    let many = iter::repeat_n(test_data_as_view.clone(), MANY_SPANS).collect::<Vec<_>>();
    let many_as_view = BytesView::from_views(many.iter().cloned());
    let many_as_vec = many_as_view.to_bytes().to_vec();

    // Create a view that differs in the very first byte, for early-exit comparison benchmarks.
    let different_first_byte = {
        let mut data = TEST_DATA.to_vec();
        data[0] = data[0].wrapping_add(1);
        let first = BytesView::copied_from_slice(&data, &memory);
        let rest = iter::repeat_n(test_data_as_view.clone(), MANY_SPANS - 1);
        BytesView::from_views(iter::once(first).chain(rest))
    };

    let ten = iter::repeat_n(test_data_as_view.clone(), 10).collect::<Vec<_>>();
    let ten_as_view = BytesView::from_views(ten.iter().cloned());

    let mut group = c.benchmark_group("BytesView");

    let allocs_op = allocs.operation("new");
    group.bench_function("new", |b| {
        b.iter_custom(|iters| {
            let _span = allocs_op.measure_thread().iterations(iters);
            time_sample(iters, BytesView::new)
        });
    });

    group.bench_function("len", |b| {
        b.iter(|| test_data_as_view.len());
    });

    group.bench_function("len_many", |b| {
        b.iter(|| many_as_view.len());
    });

    group.bench_function("is_empty", |b| {
        b.iter(|| test_data_as_view.is_empty());
    });

    let allocs_op = allocs.operation("extend_lifetime");
    group.bench_function("extend_lifetime", |b| {
        b.iter_custom(|iters| {
            let _span = allocs_op.measure_thread().iterations(iters);
            time_sample(iters, || test_data_as_view.extend_lifetime())
        });
    });

    let allocs_op = allocs.operation("extend_lifetime_many");
    group.bench_function("extend_lifetime_many", |b| {
        b.iter_custom(|iters| {
            let _span = allocs_op.measure_thread().iterations(iters);
            time_sample(iters, || many_as_view.extend_lifetime())
        });
    });

    let allocs_op = allocs.operation("from_vec");
    group.bench_function("from_vec", |b| {
        b.iter_custom(|iters| {
            let inputs = (0..iters).map(|_| Some(TEST_DATA.to_vec())).collect();
            time_sample_with_inputs(
                inputs,
                |sample_iters| allocs_op.measure_thread().iterations(sample_iters),
                |input| {
                    let input = input.take().expect("the prepared input is consumed exactly once");
                    drop(BytesView::from(black_box(input)));
                },
            )
        });
    });

    let allocs_op = allocs.operation("from_bytes");
    group.bench_function("from_bytes", |b| {
        b.iter_custom(|iters| {
            let inputs = (0..iters).map(|_| Some(Bytes::copy_from_slice(TEST_DATA))).collect();
            time_sample_with_inputs(
                inputs,
                |sample_iters| allocs_op.measure_thread().iterations(sample_iters),
                |input| {
                    let input = input.take().expect("the prepared input is consumed exactly once");
                    drop(BytesView::from(black_box(input)));
                },
            )
        });
    });

    let allocs_op = allocs.operation("slice_near");
    group.bench_function("slice_near", |b| {
        b.iter_custom(|iters| {
            let _span = allocs_op.measure_thread().iterations(iters);
            time_sample(iters, || test_data_as_view.range(black_box(0..10)))
        });
    });

    let allocs_op = allocs.operation("slice_far");
    group.bench_function("slice_far", |b| {
        b.iter_custom(|iters| {
            let _span = allocs_op.measure_thread().iterations(iters);
            time_sample(iters, || test_data_as_view.range(black_box(12300..12310)))
        });
    });

    let allocs_op = allocs.operation("slice_very_far");
    group.bench_function("slice_very_far", |b| {
        // There are 10 spans in this sequence, with our slice being from the last one.
        b.iter_custom(|iters| {
            let _span = allocs_op.measure_thread().iterations(iters);
            time_sample(iters, || ten_as_view.range(black_box(123_000..123_010)))
        });
    });

    let allocs_op = allocs.operation("consume_all_chunks");
    group.bench_function("consume_all_chunks", |b| {
        b.iter_custom(|iters| {
            let inputs = (0..iters).map(|_| test_data_as_view.clone()).collect();
            time_sample_with_inputs(
                inputs,
                |sample_iters| allocs_op.measure_thread().iterations(sample_iters),
                |seq| {
                    seq.consume_all_slices(|chunk| {
                        _ = black_box(chunk);
                    });
                },
            )
        });
    });

    group.bench_function("advance_one_byte", |b| {
        b.iter_batched_ref(
            || many_as_view.clone(),
            |seq| {
                seq.advance(1);
            },
            BatchSize::SmallInput,
        );
    });

    group.bench_function("advance_one_span", |b| {
        b.iter_batched_ref(
            || many_as_view.clone(),
            |seq| {
                seq.advance(TEST_SPAN_SIZE.get() as usize);
            },
            BatchSize::SmallInput,
        );
    });

    group.bench_function("advance_all_spans", |b| {
        b.iter_batched_ref(
            || many_as_view.clone(),
            |seq| {
                seq.advance(TEST_SPAN_SIZE.get() as usize * 10);
            },
            BatchSize::SmallInput,
        );
    });

    let allocs_op = allocs.operation("to_bytes_single_span");
    group.bench_function("to_bytes_single_span", |b| {
        // This forces it to be a single span.
        let view = BytesView::from(test_data_as_view.to_bytes());

        b.iter_custom(|iters| {
            let _span = allocs_op.measure_process().iterations(iters);
            time_sample(iters, || view.to_bytes())
        });
    });

    // Drains a single-span view one byte at a time, exercising the fused get_byte fast path
    // (read the front byte and advance within the same span in a single span lookup).
    group.bench_function("get_byte_drain", |b| {
        b.iter_batched_ref(
            || test_data_as_view.clone(),
            |seq| {
                while !seq.is_empty() {
                    black_box(seq.get_byte());
                }
            },
            BatchSize::SmallInput,
        );
    });

    // Drains a single-span view as u32 values, exercising the fused single-span numeric read path
    // (the value never straddles a span boundary, so the buffered fallback is never taken).
    group.bench_function("get_u32_le_drain", |b| {
        b.iter_batched_ref(
            || test_data_as_view.clone(),
            |seq| {
                while seq.len() >= size_of::<u32>() {
                    black_box(seq.get_u32_le());
                }
            },
            BatchSize::SmallInput,
        );
    });

    group.finish();

    let mut group = c.benchmark_group("BytesView_slow");

    group.bench_function("eq_self", |b| {
        b.iter_batched_ref(
            || many_as_view.clone(),
            |other| {
                assert!(black_box(many_as_view == *other));
            },
            BatchSize::SmallInput,
        );
    });

    group.bench_function("eq_slice", |b| {
        b.iter_batched_ref(
            || many_as_vec.as_slice(),
            |other| {
                assert!(black_box(many_as_view == *other));
            },
            BatchSize::SmallInput,
        );
    });

    group.bench_function("slices_iterate", |b| {
        b.iter(|| {
            for (data, meta) in many_as_view.slices() {
                _ = black_box(data);
                _ = black_box(meta);
            }
        });
    });

    // Measures early-exit comparison where the data differs in the first byte.
    // This isolates the overhead of starting a comparison (which previously required
    // cloning the view) from the cost of actually comparing bytes.
    group.bench_function("ne_view_early_exit", |b| {
        b.iter(|| {
            assert!(black_box(many_as_view != different_first_byte));
        });
    });

    let different_first_byte_vec = different_first_byte.to_bytes().to_vec();
    group.bench_function("ne_byte_slice_early_exit", |b| {
        b.iter(|| {
            assert!(black_box(many_as_view != different_first_byte_vec.as_slice()));
        });
    });

    let allocs_op = allocs.operation("to_bytes_many_spans");
    group.bench_function("to_bytes_many_spans", |b| {
        b.iter_custom(|iters| {
            let _span = allocs_op.measure_process().iterations(iters);
            time_sample(iters, || many_as_view.to_bytes())
        });
    });

    let allocs_op = allocs.operation("from_many");
    group.bench_function("from_many", |b| {
        b.iter_custom(|iters| {
            let inputs = (0..iters).map(|_| many.clone()).collect();
            time_sample_with_inputs(
                inputs,
                |sample_iters| allocs_op.measure_thread().iterations(sample_iters),
                |many_clones| BytesView::from_views(black_box(many_clones.iter().cloned())),
            )
        });
    });

    let allocs_op = allocs.operation("clone_many");
    group.bench_function("clone_many", |b| {
        b.iter_custom(|iters| {
            let _span = allocs_op.measure_process().iterations(iters);
            time_sample(iters, || many_as_view.clone())
        });
    });

    let allocs_op = allocs.operation("from_max_inline");
    group.bench_function("from_max_inline", |b| {
        b.iter_custom(|iters| {
            let inputs = (0..iters).map(|_| max_inline.clone()).collect();
            time_sample_with_inputs(
                inputs,
                |sample_iters| allocs_op.measure_thread().iterations(sample_iters),
                |max_inline_clones| BytesView::from_views(black_box(max_inline_clones.iter().cloned())),
            )
        });
    });

    group.finish();
}
