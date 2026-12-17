// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Callgrind benchmarks for `BytesBuf` write fast paths.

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
        reason = "Triggered by Gungraun macro expansion."
    )
)]

#[cfg(not(target_os = "linux"))]
fn main() {}

#[cfg(target_os = "linux")]
mod linux {
    use std::hint::black_box;

    use bytesbuf::BytesBuf;
    use gungraun::{library_benchmark, library_benchmark_group};

    fn setup_buf() -> BytesBuf {
        BytesBuf::with_capacity(4096)
    }

    #[library_benchmark]
    #[bench::put_u32_le(setup = setup_buf)]
    fn put_u32_le(mut buf: BytesBuf) -> BytesBuf {
        buf.put_u32_le(black_box(0x1234_5678));
        buf
    }

    library_benchmark_group!(name = buf_group; benchmarks = put_u32_le);
    gungraun::main!(library_benchmark_groups = buf_group);
}

#[cfg(target_os = "linux")]
fn main() {
    linux::main();
}
