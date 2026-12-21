// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Multithreaded tests for allocator fixtures.

use std::alloc::Layout;
use std::sync::{Arc, Barrier};
use std::thread;

use allocator_api2::alloc::Allocator;
use multitude_testing::{SendFailingAllocator, SyncFailingAllocator};

// Multiple threads contend for the shared budget without making Miri execution slow.
const THREADS: usize = 4;
// Each worker makes enough attempts to observe failed requests after the budget is exhausted.
const ATTEMPTS_PER_THREAD: usize = 4;
// This bounded budget is below the total attempts and forces contention to span the workers.
const BUDGET: usize = 5;

#[test]
fn send_failing_allocator_enforces_shared_budget_across_threads() {
    let allocator = SendFailingAllocator::new(BUDGET);
    let barrier = Arc::new(Barrier::new(THREADS));
    let layout = Layout::new::<u64>();

    let (successes, failures) = thread::scope(|scope| {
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
            let (thread_successes, thread_failures) = handle.join().unwrap();
            successes += thread_successes;
            failures += thread_failures;
        }
        (successes, failures)
    });

    // The shared atomic budget permits exactly its number of allocations across all workers.
    assert_eq!(successes, BUDGET);
    assert_eq!(failures, THREADS * ATTEMPTS_PER_THREAD - BUDGET);
    // An exhausted budget remains exhausted for later calls.
    allocator.allocate(layout).unwrap_err();
}

#[test]
fn sync_failing_allocator_enforces_shared_budget_across_threads() {
    let allocator = SyncFailingAllocator::new(BUDGET);
    let barrier = Arc::new(Barrier::new(THREADS));
    let layout = Layout::new::<u64>();

    let (successes, failures) = thread::scope(|scope| {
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
            let (thread_successes, thread_failures) = handle.join().unwrap();
            successes += thread_successes;
            failures += thread_failures;
        }
        (successes, failures)
    });

    // The shared atomic budget counts exactly the successful allocations across all workers.
    assert_eq!(successes, BUDGET);
    assert_eq!(failures, THREADS * ATTEMPTS_PER_THREAD - BUDGET);
    // An exhausted budget remains exhausted for later calls.
    allocator.allocate(layout).unwrap_err();
}
