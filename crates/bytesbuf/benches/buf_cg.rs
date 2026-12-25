// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Callgrind benchmarks for `BytesBuf` write fast paths in the `bytesbuf` package.
//!
//! Paired with `buf.rs`, which covers the same operations under wall-clock measurement. The
//! `put_slice` and `put_u32_le` benchmarks pair with the Criterion `BytesBuf/put_slice` and
//! `BytesBuf/put_u32_le` benchmarks (the Callgrind variants isolate a single write).
//!
//! Each setup function reserves the destination capacity outside the measured region so the
//! timed body exercises only the fused write into the first unfilled slice, never allocation.

#![allow(missing_docs, reason = "no need for API documentation on benchmark code")]
#![allow(
    clippy::needless_pass_by_value,
    reason = "gungraun benchmark inputs are passed and returned by value by the framework"
)]
#![cfg_attr(
    target_os = "linux",
    expect(
        clippy::exit,
        clippy::missing_docs_in_private_items,
        unused_qualifications,
        reason = "Triggered by Gungraun macro expansion. Upstream tracking issues are pending."
    )
)]

#[cfg(not(target_os = "linux"))]
fn main() {
    // Gungraun requires Valgrind, which is Linux-only.
}

#[cfg(target_os = "linux")]
mod linux {
    use std::hint::black_box;
    use std::num::NonZero;

    use bytesbuf::mem::testing::{FixedBlockMemory, TransparentMemory};
    use bytesbuf::{BytesBuf, BytesView};
    use gungraun::{library_benchmark, library_benchmark_group};

    // A single block large enough that small writes always fit in the first unfilled slice.
    const RESERVE_BYTES: usize = 4096;
    const WRITE: &[u8] = &[0xAB; 16];

    // Match the Criterion cycle size: a short copy with enough branch and reference-count work to measure.
    const FREEZE_BLOCK_SIZE: NonZero<u32> = NonZero::new(64).expect("the benchmark block size is nonzero");
    const FREEZE_FULL_DATA: &[u8] = &[0xAB; FREEZE_BLOCK_SIZE.get() as usize];
    const FREEZE_PARTIAL_DATA: &[u8] = &[0xAB; FREEZE_BLOCK_SIZE.get() as usize - 1];

    fn reserved() -> BytesBuf {
        TransparentMemory::new().reserve(RESERVE_BYTES)
    }

    fn freeze_reserved() -> BytesBuf {
        FixedBlockMemory::new(FREEZE_BLOCK_SIZE).reserve(FREEZE_BLOCK_SIZE.get() as usize)
    }

    // Fused single-slice write of a small slice.
    #[library_benchmark]
    #[bench::single_span(reserved())]
    fn bytes_buf_put_slice(mut buf: BytesBuf) -> BytesBuf {
        buf.put_slice(black_box(WRITE));
        buf
    }

    // Fused single-slice numeric write.
    #[library_benchmark]
    #[bench::single_span(reserved())]
    fn bytes_buf_put_u32_le(mut buf: BytesBuf) -> BytesBuf {
        buf.put_u32_le(black_box(0x1234_5678_u32));
        buf
    }

    // Complete fill-freeze-consume cycle that exhausts one builder.
    #[library_benchmark]
    #[bench::single_span(freeze_reserved())]
    fn bytes_buf_freeze_full_cycle(mut buf: BytesBuf) -> (BytesBuf, BytesView) {
        buf.put_slice(black_box(FREEZE_FULL_DATA));
        let view = buf.consume_all();
        (buf, view)
    }

    // Complete fill-freeze-consume cycle that leaves spare capacity in one builder.
    #[library_benchmark]
    #[bench::single_span(freeze_reserved())]
    fn bytes_buf_freeze_partial_cycle(mut buf: BytesBuf) -> (BytesBuf, BytesView) {
        buf.put_slice(black_box(FREEZE_PARTIAL_DATA));
        let view = buf.consume_all();
        (buf, view)
    }

    library_benchmark_group!(
        name = bytes_buf;
        benchmarks = bytes_buf_put_slice, bytes_buf_put_u32_le, bytes_buf_freeze_full_cycle, bytes_buf_freeze_partial_cycle
    );
}

#[cfg(target_os = "linux")]
use gungraun::{Callgrind, LibraryBenchmarkConfig};
#[cfg(target_os = "linux")]
pub use linux::bytes_buf;

#[cfg(target_os = "linux")]
gungraun::main!(
    config = LibraryBenchmarkConfig::default()
        .tool(Callgrind::with_args(["--branch-sim=yes"]));
    library_benchmark_groups = bytes_buf
);
