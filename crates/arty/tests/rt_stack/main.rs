// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Arty thread stack-size probes isolated from other runtime contracts.

use arty::runtime::{Runtime, ThreadPool};
use arty_testing::define_support;
use support::JoinHandleExt as _;

define_support!();

/// A stack size for pool threads, and the size of a stack frame that needs it.
///
/// The frame does not fit on the default stack of a Rust thread, also not when
/// mutation testing raises that default to 16 MiB with `RUST_MIN_STACK`.
const LARGE_STACK: usize = 64 * 1024 * 1024;
const LARGE_FRAME: usize = 24 * 1024 * 1024;

#[expect(
    clippy::large_stack_arrays,
    clippy::large_stack_frames,
    reason = "the frame must not fit on a default thread stack"
)]
fn use_a_large_stack_frame() -> usize {
    let buffer = [1_u8; LARGE_FRAME];
    std::hint::black_box(&buffer).len()
}

#[test]
#[cfg_attr(
    miri,
    ignore = "Miri does not limit thread stacks; the native and cargo careful suites run this test"
)]
fn blocking_threads_use_the_stack_size_of_the_thread_pool() {
    let runtime = Runtime::builder()
        .thread_pool(ThreadPool::new().stack_size(LARGE_STACK))
        .build()
        .unwrap();

    let length = runtime.scheduler().spawn_blocking(use_a_large_stack_frame).join().unwrap();

    assert_eq!(length, LARGE_FRAME);
    runtime.stop().unwrap();
}

#[test]
#[cfg_attr(
    miri,
    ignore = "Miri does not limit thread stacks; the native and cargo careful suites run this test"
)]
fn async_workers_use_the_stack_size_of_the_thread_pool() {
    let runtime = Runtime::builder()
        .thread_pool(ThreadPool::new().stack_size(LARGE_STACK))
        .build()
        .unwrap();

    let length = runtime.scheduler().block_on(async |_| use_a_large_stack_frame()).unwrap();

    assert_eq!(length, LARGE_FRAME);
    runtime.stop().unwrap();
}
