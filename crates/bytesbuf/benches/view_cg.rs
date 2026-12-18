// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Callgrind benchmarks for `BytesView` read fast paths.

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

    use bytesbuf::{BytesBuf, BytesView};
    use gungraun::{library_benchmark, library_benchmark_group};

    fn setup_view() -> BytesView {
        BytesBuf::from_slice(&[0x5Au8; 4096]).into_view()
    }

    #[library_benchmark]
    #[bench::get_u32_le(setup = setup_view)]
    fn get_u32_le(mut view: BytesView) -> (u32, BytesView) {
        let v = view.get_u32_le();
        (black_box(v), view)
    }

    library_benchmark_group!(name = view_group; benchmarks = get_u32_le);
    gungraun::main!(library_benchmark_groups = view_group);
}

#[cfg(target_os = "linux")]
fn main() {
    linux::main();
}
