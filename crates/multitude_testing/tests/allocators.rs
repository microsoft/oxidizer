// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Multithreaded tests for allocator fixtures.

use std::alloc::Layout;
use std::panic::catch_unwind;
use std::sync::{Arc, Barrier};
use std::{slice, thread};

use allocator_api2::alloc::{AllocError, Allocator};
use multitude_testing::{PanicOnceDeallocator, SendFailingAllocator};

// Multiple threads contend for the shared budget without making Miri execution slow.
const THREADS: usize = 4;
// Each worker makes enough attempts to observe failed requests after the budget is exhausted.
const ATTEMPTS_PER_THREAD: usize = 4;
// This bounded budget is below the total attempts and forces contention to span the workers.
const BUDGET: usize = 5;

/// Runs bounded allocation contention against a shared allocator budget.
fn run_budget_contention(allocator: &(impl Allocator + Clone + Send)) -> (usize, usize) {
    let barrier = Arc::new(Barrier::new(THREADS));
    let layout = Layout::new::<u64>();

    thread::scope(|scope| {
        let mut handles = Vec::with_capacity(THREADS);
        for _ in 0..THREADS {
            handles.push(scope.spawn({
                let allocator = allocator.clone();
                let barrier = Arc::clone(&barrier);
                move || {
                    barrier.wait();
                    let mut successes = 0;
                    let mut failures = 0;
                    for _ in 0..ATTEMPTS_PER_THREAD {
                        match allocator.allocate(layout) {
                            Ok(pointer) => {
                                // SAFETY: The allocator returned `pointer` for `layout`, and the
                                // pointer has not been used or deallocated elsewhere.
                                unsafe { allocator.deallocate(pointer.cast(), layout) };
                                successes += 1;
                            }
                            Err(_) => failures += 1,
                        }
                    }
                    (successes, failures)
                }
            }));
        }

        let mut successes = 0;
        let mut failures = 0;
        for handle in handles {
            let (thread_successes, thread_failures) = handle.join().expect("allocator contention worker thread must not panic");
            successes += thread_successes;
            failures += thread_failures;
        }
        (successes, failures)
    })
}

#[test]
fn send_failing_allocator_enforces_shared_budget_across_threads() {
    let allocator = SendFailingAllocator::new(BUDGET);
    let layout = Layout::new::<u64>();

    let (successes, failures) = run_budget_contention(&allocator);

    // The shared budget caps successful allocations, and this test assumes the small backing allocations succeed.
    assert_eq!(successes, BUDGET);
    assert_eq!(failures, THREADS * ATTEMPTS_PER_THREAD - BUDGET);
    // An exhausted budget remains exhausted for later calls.
    allocator.allocate(layout).unwrap_err();
}

#[test]
fn panic_once_deallocator_panics_once_across_threads() {
    let allocator = PanicOnceDeallocator::default();
    let barrier = Arc::new(Barrier::new(THREADS));
    let layout = Layout::new::<u64>();

    let panics = thread::scope(|scope| {
        let mut handles = Vec::with_capacity(THREADS);
        for _ in 0..THREADS {
            handles.push(scope.spawn({
                let allocator = allocator.clone();
                let barrier = Arc::clone(&barrier);
                move || {
                    barrier.wait();
                    let pointer = allocator.allocate(layout).unwrap();

                    catch_unwind(|| {
                        // SAFETY: `pointer` came from this allocator and no
                        // other worker can access or release it.
                        unsafe { allocator.deallocate(pointer.cast(), layout) };
                    })
                    .is_err()
                }
            }));
        }

        handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .filter(|panicked| *panicked)
            .count()
    });

    assert_eq!(panics, 1);
    assert_eq!(allocator.live_allocations(), 0);
}

#[test]
fn panic_once_deallocator_grow_preserves_allocation() {
    let allocator = PanicOnceDeallocator::default();
    let old_layout = Layout::array::<u8>(2).unwrap();
    let new_layout = Layout::array::<u8>(4).unwrap();
    let pointer = allocator.allocate(old_layout).unwrap().cast::<u8>();
    let contents = [0xA5, 0x5A];
    // SAFETY: `pointer` owns `old_layout` and has exclusive writable storage for `contents`.
    unsafe { pointer.as_ptr().copy_from_nonoverlapping(contents.as_ptr(), contents.len()) };

    // The rejected resize must leave ownership and initialized contents with the caller.
    // SAFETY: `pointer` belongs to this allocator with `old_layout`, and `new_layout` grows it.
    let result = unsafe { allocator.grow(pointer, old_layout, new_layout) };
    assert!(matches!(result, Err(AllocError)));
    assert_eq!(allocator.live_allocations(), 1);
    // SAFETY: A failed resize retains `pointer` and all initialized bytes in `old_layout`.
    assert_eq!(unsafe { slice::from_raw_parts(pointer.as_ptr(), contents.len()) }, contents);

    // A rejected resize must not consume the one-shot panic reserved for deallocation.
    // SAFETY: The failed resize retains `pointer` with `old_layout`, so this call releases it.
    assert!(catch_unwind(|| unsafe { allocator.deallocate(pointer, old_layout) }).is_err());
    assert_eq!(allocator.live_allocations(), 0);
}

#[test]
fn panic_once_deallocator_grow_zeroed_preserves_allocation() {
    let allocator = PanicOnceDeallocator::default();
    let old_layout = Layout::array::<u8>(2).unwrap();
    let new_layout = Layout::array::<u8>(4).unwrap();
    let pointer = allocator.allocate(old_layout).unwrap().cast::<u8>();
    let contents = [0xA5, 0x5A];
    // SAFETY: `pointer` owns `old_layout` and has exclusive writable storage for `contents`.
    unsafe { pointer.as_ptr().copy_from_nonoverlapping(contents.as_ptr(), contents.len()) };

    // The rejected resize must leave ownership and initialized contents with the caller.
    // SAFETY: `pointer` belongs to this allocator with `old_layout`, and `new_layout` grows it.
    let result = unsafe { allocator.grow_zeroed(pointer, old_layout, new_layout) };
    assert!(matches!(result, Err(AllocError)));
    assert_eq!(allocator.live_allocations(), 1);
    // SAFETY: A failed resize retains `pointer` and all initialized bytes in `old_layout`.
    assert_eq!(unsafe { slice::from_raw_parts(pointer.as_ptr(), contents.len()) }, contents);

    // A rejected resize must not consume the one-shot panic reserved for deallocation.
    // SAFETY: The failed resize retains `pointer` with `old_layout`, so this call releases it.
    assert!(catch_unwind(|| unsafe { allocator.deallocate(pointer, old_layout) }).is_err());
    assert_eq!(allocator.live_allocations(), 0);
}

#[test]
fn panic_once_deallocator_shrink_preserves_allocation() {
    let allocator = PanicOnceDeallocator::default();
    let old_layout = Layout::array::<u8>(2).unwrap();
    let new_layout = Layout::array::<u8>(1).unwrap();
    let pointer = allocator.allocate(old_layout).unwrap().cast::<u8>();
    let contents = [0xA5, 0x5A];
    // SAFETY: `pointer` owns `old_layout` and has exclusive writable storage for `contents`.
    unsafe { pointer.as_ptr().copy_from_nonoverlapping(contents.as_ptr(), contents.len()) };

    // The rejected resize must leave ownership and initialized contents with the caller.
    // SAFETY: `pointer` belongs to this allocator with `old_layout`, and `new_layout` shrinks it.
    let result = unsafe { allocator.shrink(pointer, old_layout, new_layout) };
    assert!(matches!(result, Err(AllocError)));
    assert_eq!(allocator.live_allocations(), 1);
    // SAFETY: A failed resize retains `pointer` and all initialized bytes in `old_layout`.
    assert_eq!(unsafe { slice::from_raw_parts(pointer.as_ptr(), contents.len()) }, contents);

    // A rejected resize must not consume the one-shot panic reserved for deallocation.
    // SAFETY: The failed resize retains `pointer` with `old_layout`, so this call releases it.
    assert!(catch_unwind(|| unsafe { allocator.deallocate(pointer, old_layout) }).is_err());
    assert_eq!(allocator.live_allocations(), 0);
}
