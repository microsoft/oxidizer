// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Head-to-head release benchmark runner for Rust 1.100 Option B `bytesbuf`,
//! `rallocator`, `bytesbuf_io` (`dyn Read + Write`), and Arty I/O stacks
//! (`arty_iocp`, `arty_rio` + Windows 11 `IoRing`, `arty_mio_io`, `arty_uring`).

#![allow(
    clippy::unwrap_used,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_lossless,
    clippy::too_many_lines,
    clippy::needless_borrows_for_generic_args,
    clippy::doc_markdown,
    clippy::similar_names,
    reason = "benchmark harness"
)]

mod buf_bench;
mod dyn_bench;
mod io_bench;

#[cfg(feature = "alloc-snmalloc")]
#[global_allocator]
static GLOBAL: rallocator::Rallocator<rallocator::backend::Snmalloc> = rallocator::Rallocator::snmalloc();

#[cfg(all(feature = "alloc-mimalloc", not(feature = "alloc-snmalloc")))]
#[global_allocator]
static GLOBAL: rallocator::Rallocator<rallocator::backend::Mimalloc> = rallocator::Rallocator::mimalloc();

#[cfg(all(feature = "alloc-system", not(feature = "alloc-snmalloc"), not(feature = "alloc-mimalloc")))]
#[global_allocator]
static GLOBAL: std::alloc::System = std::alloc::System;

fn allocator_name() -> &'static str {
    #[cfg(feature = "alloc-snmalloc")]
    {
        "rallocator::Snmalloc"
    }
    #[cfg(all(feature = "alloc-mimalloc", not(feature = "alloc-snmalloc")))]
    {
        "rallocator::Mimalloc"
    }
    #[cfg(all(feature = "alloc-system", not(feature = "alloc-snmalloc"), not(feature = "alloc-mimalloc")))]
    {
        "std::alloc::System"
    }
    #[cfg(not(any(feature = "alloc-snmalloc", feature = "alloc-mimalloc", feature = "alloc-system")))]
    {
        "default"
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let filter = args.first().map_or("all", String::as_str);

    println!("================================================================================");
    println!("Rust 1.100 Option B Benchmark Suite | Global Allocator: {}", allocator_name());
    println!("================================================================================");

    if filter == "all" || filter == "buf" {
        buf_bench::run(allocator_name());
    }
    if filter == "all" || filter == "dyn" {
        dyn_bench::run(allocator_name());
    }
    if filter == "all" || filter == "io" {
        io_bench::run(allocator_name());
    }
}
