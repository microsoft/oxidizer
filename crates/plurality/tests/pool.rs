// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.
#![allow(
    clippy::allow_attributes,
    clippy::clone_on_ref_ptr,
    clippy::unwrap_used,
    clippy::assertions_on_result_states,
    clippy::cast_possible_truncation,
    clippy::collection_is_never_read,
    clippy::items_after_statements,
    clippy::many_single_char_names,
    clippy::borrow_as_ptr,
    clippy::doc_markdown,
    clippy::cast_precision_loss,
    reason = "test code"
)]

//! Tests for the `Pool` and `PoolBuilder`: construction, introspection, chunk
//! growth, slot reuse, bounded-pool exhaustion, allocator failure, teardown,
//! and concurrent frees.

mod common;

use core::alloc::Layout;
use core::ptr::{NonNull, from_ref};
use std::cell::{Cell, RefCell};
use std::error::Error;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::{Rc as StdRc, Weak as StdWeak};
use std::sync::Arc as StdArc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;

use allocator_api2::alloc::{AllocError as BackingAllocError, Allocator, Global};
use common::DropCounter;
use plurality::{AllocError, Arc, Box as PoolBox, Pool, Rc};

/// A full, single-slot bounded pool plus the handle keeping it full.
fn full_pool() -> (Pool<u32>, PoolBox<u32>) {
    let pool = Pool::<u32>::builder().chunk_size(1).max_chunks(1).build();
    let held = pool.alloc_box(0);
    (pool, held)
}

// ── construction & introspection ─────────────────────────────────────────

#[test]
fn constructors_and_builder() {
    let _ = Pool::<u32>::new();
    let _ = Pool::<u32>::default();
    // The builder is obtained from its target type, not constructed directly.
    let _ = Pool::<u32>::builder();
    // allocator() swaps the allocator type; build with the global one.
    let pool = Pool::<u32>::builder().chunk_size(8).allocator(Global).build();
    let b = pool.alloc_box(1);
    assert_eq!(*b, 1);
}

#[test]
fn introspection() {
    let bounded = Pool::<u32>::builder().chunk_size(4).max_chunks(3).build();
    assert_eq!(bounded.chunk_size(), 4);
    assert_eq!(bounded.max_chunks(), Some(3));
    assert_eq!(bounded.max_capacity(), Some(12));
    assert_eq!(bounded.chunks_allocated(), 0);
    assert_eq!(bounded.capacity(), 0);
    assert!(bounded.is_empty());
    assert_eq!(bounded.available(), 0);

    let a = bounded.alloc_box(1);
    let b = bounded.alloc_arc(2);
    assert_eq!(bounded.len(), 2);
    assert!(!bounded.is_empty());
    assert_eq!(bounded.chunks_allocated(), 1);
    assert_eq!(bounded.capacity(), 4);
    assert_eq!(bounded.available(), 2);
    drop((a, b));

    let unbounded = Pool::<u32>::new();
    assert_eq!(unbounded.max_chunks(), None);
    assert_eq!(unbounded.max_capacity(), None);
}

#[test]
fn closure_and_uninit_constructors() {
    let pool = Pool::<u32>::builder().chunk_size(8).build();

    assert_eq!(*pool.alloc_box_with(|| 1), 1);
    assert_eq!(*pool.alloc_arc_with(|| 2), 2);
    assert_eq!(*pool.alloc_with(|| 3), 3);
    assert_eq!(*pool.alloc_rc_with(|| 4), 4);

    let mut ub = pool.alloc_uninit_box();
    ub.write(5);
    // SAFETY: written just above.
    assert_eq!(*unsafe { ub.assume_init() }, 5);

    let mut ua = pool.alloc_uninit_arc();
    Arc::get_mut(&mut ua).unwrap().write(6);
    // SAFETY: written just above.
    assert_eq!(*unsafe { ua.assume_init() }, 6);

    let mut ul = pool.alloc_uninit();
    ul.write(7);
    // SAFETY: written just above.
    assert_eq!(*unsafe { ul.assume_init() }, 7);

    let mut ur = pool.alloc_uninit_rc();
    Rc::get_mut(&mut ur).unwrap().write(8);
    // SAFETY: written just above.
    assert_eq!(*unsafe { ur.assume_init() }, 8);
}

// ── growth & slot reuse ──────────────────────────────────────────────────

#[test]
fn growth_across_chunks() {
    let pool = Pool::<usize>::builder().chunk_size(4).build();
    assert_eq!(pool.chunk_size(), 4);
    let mut held = Vec::new();
    for i in 0..10 {
        held.push(pool.alloc_box(i));
    }
    assert_eq!(pool.chunks_allocated(), 3); // ceil(10/4)
    assert_eq!(pool.capacity(), 12);
    assert_eq!(pool.len(), 10);
    for (i, b) in held.iter().enumerate() {
        assert_eq!(**b, i);
    }
}

#[test]
fn chunk_size_rounds_to_power_of_two() {
    let pool = Pool::<u8>::builder().chunk_size(5).build();
    assert_eq!(pool.chunk_size(), 8);
}

#[test]
fn slot_reuse_keeps_capacity() {
    let pool = Pool::<u32>::builder().chunk_size(4).build();
    let b = pool.alloc_box(1);
    drop(b);
    let b = pool.alloc_box(2);
    let _c = pool.alloc_box(3);
    assert_eq!(*b, 2);
    assert_eq!(pool.chunks_allocated(), 1);
}

#[test]
fn single_slot_chunks_grow_one_chunk_per_allocation() {
    // chunk_size == 1 exercises the `grow` path that reserves the only slot and
    // splices nothing.
    let pool = Pool::<u32>::builder().chunk_size(1).build();
    let a = pool.alloc_box(10);
    let b = pool.alloc_box(20);
    let c = pool.alloc_box(30);
    assert_eq!((*a, *b, *c), (10, 20, 30));
    assert_eq!(pool.chunks_allocated(), 3);
}

// ── exhaustion ───────────────────────────────────────────────────────────

#[test]
fn bounded_pool_reports_full_and_recovers() {
    let pool = Pool::<u32>::builder().chunk_size(2).max_chunks(1).build();
    assert_eq!(pool.max_capacity(), Some(2));
    let a = pool.alloc_box(1);
    let b = pool.alloc_box(2);
    assert!(pool.try_alloc_box(3).is_err());
    drop(a);
    // A slot freed; allocation should succeed again.
    let c = pool.alloc_box(4);
    assert_eq!(*c, 4);
    drop((b, c));
}

#[test]
fn rejected_value_is_dropped_when_full() {
    let counter = StdArc::new(AtomicUsize::new(0));
    let pool = Pool::<DropCounter>::builder().chunk_size(1).max_chunks(1).build();
    let _held = pool.alloc_box(DropCounter(counter.clone()));
    // The pool is full: the rejected value's destructor must run (it is not
    // handed back to the caller).
    assert!(pool.try_alloc_box(DropCounter(counter.clone())).is_err());
    assert_eq!(counter.load(Ordering::SeqCst), 1);
    // A `_with` closure must not run at all when the pool is full.
    let mut called = false;
    assert!(
        pool.try_alloc_box_with(|| {
            called = true;
            DropCounter(counter.clone())
        })
        .is_err()
    );
    assert!(!called);
    assert_eq!(counter.load(Ordering::SeqCst), 1);
}

#[test]
fn try_alloc_with_does_not_call_closure_when_full() {
    let pool = Pool::<u32>::builder().chunk_size(1).max_chunks(1).build();
    let _a = pool.alloc_box(1);
    let called = Cell::new(false);
    let res = pool.try_alloc_box_with(|| {
        called.set(true);
        99
    });
    assert!(res.is_err());
    assert!(!called.get(), "closure must not run when the pool is full");
}

#[test]
fn closure_panic_returns_slot_to_pool() {
    // Unwinding must return the only slot to this bounded pool.
    fn check(alloc_panics: impl Fn(&Pool<u32>)) {
        let pool = Pool::<u32>::builder().chunk_size(1).max_chunks(1).build();

        let panicked = catch_unwind(AssertUnwindSafe(|| alloc_panics(&pool)));
        assert!(panicked.is_err(), "the closure was expected to panic");
        assert_eq!(pool.len(), 0, "the panicked allocation must not stay live");

        let recovered = pool.try_alloc_box(7);
        assert!(recovered.is_ok(), "the slot was not returned to the pool after the panic");
        assert_eq!(*recovered.unwrap(), 7);
    }

    check(|p| {
        let _ = p.try_alloc_box_with(|| panic!("boom"));
    });
    check(|p| {
        let _ = p.try_alloc_arc_with(|| panic!("boom"));
    });
    check(|p| {
        let _ = p.try_alloc_with(|| panic!("boom"));
    });
    check(|p| {
        let _ = p.try_alloc_rc_with(|| panic!("boom"));
    });
}

struct PanicOnce(StdArc<AtomicBool>);

impl Drop for PanicOnce {
    fn drop(&mut self) {
        // Only the first drop panics, allowing slot reclamation to be checked.
        let dropped_before = self.0.swap(true, Ordering::SeqCst);
        assert!(dropped_before, "PanicOnce panics on its first drop");
    }
}

#[test]
fn panicking_destructor_returns_refcounted_slots() {
    fn check_box() {
        let panicked = StdArc::new(AtomicBool::new(false));
        let pool = Pool::<PanicOnce>::builder().chunk_size(1).max_chunks(1).build();
        assert!(
            catch_unwind(AssertUnwindSafe(|| {
                drop(pool.alloc_box(PanicOnce(panicked.clone())));
            }))
            .is_err()
        );
        assert_eq!(pool.len(), 0);
        drop(pool.alloc_box(PanicOnce(panicked)));
    }

    fn check_arc() {
        let panicked = StdArc::new(AtomicBool::new(false));
        let pool = Pool::<PanicOnce>::builder().chunk_size(1).max_chunks(1).build();
        assert!(
            catch_unwind(AssertUnwindSafe(|| {
                drop(pool.alloc_arc(PanicOnce(panicked.clone())));
            }))
            .is_err()
        );
        assert_eq!(pool.len(), 0);
        drop(pool.alloc_arc(PanicOnce(panicked)));
    }

    fn check_rc() {
        let panicked = StdArc::new(AtomicBool::new(false));
        let pool = Pool::<PanicOnce>::builder().chunk_size(1).max_chunks(1).build();
        assert!(
            catch_unwind(AssertUnwindSafe(|| {
                drop(pool.alloc_rc(PanicOnce(panicked.clone())));
            }))
            .is_err()
        );
        assert_eq!(pool.len(), 0);
        drop(pool.alloc_rc(PanicOnce(panicked)));
    }

    check_box();
    check_arc();
    check_rc();
}

#[test]
fn try_alloc_uninit_reports_full() {
    let pool = Pool::<u32>::builder().chunk_size(1).max_chunks(1).build();
    let _a = pool.alloc_uninit_box();
    assert!(pool.try_alloc_uninit_box().is_err());
}

#[test]
fn try_alloc_reports_full() {
    let (pool, _held) = full_pool();

    assert!(pool.try_alloc_box(11).is_err());
    assert!(pool.try_alloc_arc(12).is_err());
    assert!(pool.try_alloc(13).is_err());
    assert!(pool.try_alloc_rc(14).is_err());

    assert!(pool.try_alloc_box_with(|| 21).is_err());
    assert!(pool.try_alloc_arc_with(|| 22).is_err());
    assert!(pool.try_alloc_with(|| 23).is_err());
    assert!(pool.try_alloc_rc_with(|| 24).is_err());

    assert!(pool.try_alloc_uninit_box().is_err());
    assert!(pool.try_alloc_uninit_arc().is_err());
    assert!(pool.try_alloc_uninit().is_err());
    assert!(pool.try_alloc_uninit_rc().is_err());
}

#[test]
fn alloc_error_formatting() {
    // A full bounded pool reports capacity exhaustion, not allocator failure.
    let (pool, _held) = full_pool();
    let err: AllocError = pool.try_alloc_box(99).unwrap_err();
    assert!(err.is_capacity_exhausted());
    assert!(!err.is_allocator_failure());
    assert_eq!(format!("{err:?}"), "AllocError { kind: CapacityExhausted }");
    assert_eq!(format!("{err}"), "the pool reached its maximum capacity");

    // `AllocError` always implements `core::error::Error` (even in `no_std`),
    // so it can be used as a trait object regardless of the `std` feature.
    let as_err: &dyn Error = &err;
    assert_eq!(as_err.to_string(), "the pool reached its maximum capacity");
    assert!(as_err.source().is_none());
}

// ── every panicking allocator arm (covers each `pool_full()` call site) ──

macro_rules! full_panics {
    ($name:ident, $method:ident $(, $arg:expr)?) => {
        #[test]
        #[should_panic(expected = "the pool reached its maximum capacity")]
        fn $name() {
            let (pool, _held) = full_pool();
            let _ = pool.$method($($arg)?);
        }
    };
}

full_panics!(panic_alloc_box, alloc_box, 1);
full_panics!(panic_alloc_arc, alloc_arc, 1);
full_panics!(panic_alloc_arc_pin, alloc_arc_pin, 1);
full_panics!(panic_alloc, alloc, 1);
full_panics!(panic_alloc_rc, alloc_rc, 1);
full_panics!(panic_alloc_rc_pin, alloc_rc_pin, 1);
full_panics!(panic_alloc_box_with, alloc_box_with, || 1);
full_panics!(panic_alloc_arc_with, alloc_arc_with, || 1);
full_panics!(panic_alloc_arc_pin_with, alloc_arc_pin_with, || 1);
full_panics!(panic_alloc_with, alloc_with, || 1);
full_panics!(panic_alloc_rc_with, alloc_rc_with, || 1);
full_panics!(panic_alloc_rc_pin_with, alloc_rc_pin_with, || 1);
full_panics!(panic_alloc_uninit_box, alloc_uninit_box);
full_panics!(panic_alloc_uninit_arc, alloc_uninit_arc);
full_panics!(panic_alloc_uninit, alloc_uninit);
full_panics!(panic_alloc_uninit_rc, alloc_uninit_rc);

// ── builder validation panics ────────────────────────────────────────────

#[test]
#[should_panic(expected = "chunk_size must be >= 1")]
fn chunk_size_zero_panics() {
    let _ = Pool::<u32>::builder().chunk_size(0).build();
}

#[test]
#[should_panic(expected = "chunk_size exceeds the largest slot count")]
fn chunk_size_too_large_panics() {
    let _ = Pool::<u32>::builder().chunk_size((1 << 31) + 1).build();
}

#[test]
fn capacity_overflow_panics() {
    let max_chunks = (u64::from(u32::MAX) / 4 + 1) as u32;
    let panic = catch_unwind(|| {
        let _ = Pool::<u32>::builder().chunk_size(3).max_chunks(max_chunks).build();
    })
    .unwrap_err();
    let panic = panic
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| panic.downcast_ref::<&str>().copied())
        .unwrap();

    assert!(panic.contains("requested chunk_size 3"));
    assert!(panic.contains("rounded chunk_size 4"));
    assert!(panic.contains(&format!("max_chunks {max_chunks}")));
    assert!(panic.contains(&format!("effective product {}", 4_u64 * u64::from(max_chunks))));
    #[cfg(target_pointer_width = "64")]
    let slot_ceiling = u64::from(u32::MAX);
    #[cfg(not(target_pointer_width = "64"))]
    let slot_ceiling = usize::MAX as u64 - 1;
    assert!(panic.contains(&format!("slot ceiling {slot_ceiling}")));
}

#[test]
fn layout_overflow_panic_names_type_and_effective_geometry() {
    type LargePayload = [u8; 1_usize << (usize::BITS as usize / 2)];

    let panic = catch_unwind(|| {
        let _ = Pool::<LargePayload>::builder().chunk_size(1 << 31).build();
    })
    .unwrap_err();
    let panic = panic
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| panic.downcast_ref::<&str>().copied())
        .unwrap();

    assert!(panic.contains(core::any::type_name::<LargePayload>()));
    assert!(panic.contains(&format!(
        "effective slot stride {} bytes",
        std::mem::size_of::<LargePayload>() + 2 * size_of::<u32>()
    )));
    assert!(panic.contains("effective chunk size 2147483648 slots"));
}

#[test]
fn builder_debug_needs_no_debug_bounds_and_omits_allocator_state() {
    struct Payload;
    struct AllocatorState(u64);

    // SAFETY: this allocator never returns memory, so no pointer is later
    // deallocated through it.
    unsafe impl Allocator for AllocatorState {
        fn allocate(&self, _layout: Layout) -> Result<NonNull<[u8]>, BackingAllocError> {
            _ = self.0;
            Err(BackingAllocError)
        }

        unsafe fn deallocate(&self, _ptr: NonNull<u8>, _layout: Layout) {
            unreachable!("the allocator never returns an allocation")
        }
    }

    let rendered = format!(
        "{:?}",
        Pool::<Payload>::builder()
            .chunk_size(7)
            .max_chunks(9)
            .allocator(AllocatorState(123_456_789))
    );

    assert!(rendered.contains("chunk_size: 7"));
    assert!(rendered.contains("max_chunks: Some(9)"));
    assert!(!rendered.contains("PhantomData"));
    assert!(!rendered.contains("123456789"));
}

// ── custom allocators ────────────────────────────────────────────────────

// A custom allocator that always fails — exercises `grow`'s allocator-error arm.
struct FailingAllocator;

// SAFETY: `allocate` always returns `Err`, so no memory is ever handed out and
// `deallocate` is never called with a pointer from this allocator.
unsafe impl Allocator for FailingAllocator {
    fn allocate(&self, _layout: Layout) -> Result<NonNull<[u8]>, BackingAllocError> {
        Err(BackingAllocError)
    }
    unsafe fn deallocate(&self, _ptr: NonNull<u8>, _layout: Layout) {}
}

#[test]
fn allocator_failure_surfaces_as_allocator_failure() {
    let pool = Pool::<u32>::builder().chunk_size(4).allocator(FailingAllocator).build();
    // The first allocation must grow a chunk; the allocator fails, so the error
    // identifies a failed memory request as the cause, not a capacity limit.
    let err = pool.try_alloc_box(1).unwrap_err();
    assert!(err.is_allocator_failure());
    assert!(!err.is_capacity_exhausted());
    assert_eq!(format!("{err}"), "the pool could not obtain required memory");
}

// An allocator that tracks the number of live bytes, to prove memory is freed.
#[derive(Clone)]
struct CountingAllocator(StdArc<AtomicUsize>);

// SAFETY: forwards to `Global` and only adjusts a counter by the same `layout`.
unsafe impl Allocator for CountingAllocator {
    fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, BackingAllocError> {
        let p = Global.allocate(layout)?;
        self.0.fetch_add(layout.size(), Ordering::SeqCst);
        Ok(p)
    }
    unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
        // SAFETY: same contract as `Global::deallocate`.
        unsafe { Global.deallocate(ptr, layout) };
        self.0.fetch_sub(layout.size(), Ordering::SeqCst);
    }
}

#[test]
fn pool_drop_frees_chunks() {
    use std::sync::atomic::Ordering::SeqCst;
    let live = StdArc::new(AtomicUsize::new(0));
    {
        let pool = Pool::<u64>::builder()
            .chunk_size(8)
            .allocator(CountingAllocator(live.clone()))
            .build();
        let a = pool.alloc_box(1);
        let b = pool.alloc_box(2);
        assert!(live.load(SeqCst) > 0, "a chunk must have been allocated");
        drop((a, b));
    } // dropping the pool must tear it down and free the chunk
    assert_eq!(live.load(SeqCst), 0, "Pool::drop must free every chunk");
}

// ── teardown & concurrency ───────────────────────────────────────────────

#[test]
fn drops_run_exactly_once() {
    let counter = StdArc::new(AtomicUsize::new(0));
    let pool = Pool::<DropCounter>::builder().chunk_size(4).build();
    {
        let mut held = Vec::new();
        for _ in 0..10 {
            held.push(pool.alloc_box(DropCounter(counter.clone())));
        }
        assert_eq!(counter.load(Ordering::SeqCst), 0);
    }
    assert_eq!(counter.load(Ordering::SeqCst), 10);
}

#[test]
fn handles_outlive_the_pool() {
    let counter = StdArc::new(AtomicUsize::new(0));
    let pool = Pool::<DropCounter>::builder().chunk_size(2).build();
    let a = pool.alloc_arc(DropCounter(counter.clone()));
    let b = pool.alloc_box(DropCounter(counter.clone()));
    drop(pool); // pool handle gone, but a and b keep the backing alive
    assert_eq!(counter.load(Ordering::SeqCst), 0);
    drop(a);
    assert_eq!(counter.load(Ordering::SeqCst), 1);
    drop(b);
    assert_eq!(counter.load(Ordering::SeqCst), 2);
}

#[test]
fn send_pool_to_another_thread() {
    let pool = Pool::<u32>::builder().chunk_size(8).build();
    let b = pool.alloc_box(123);
    let join = thread::spawn(move || {
        let b2 = pool.alloc_box(456);
        *b2 + pool.len() as u32
    });
    assert_eq!(*b, 123);
    let r = join.join().unwrap();
    assert_eq!(r, 456 + 2);
}

#[test]
#[cfg_attr(
    miri,
    ignore = "throughput stress test is too slow under Miri; the concurrent free path is covered by loom"
)]
fn concurrent_frees() {
    let counter = StdArc::new(AtomicUsize::new(0));
    let pool = Pool::<DropCounter>::builder().chunk_size(64).build();

    const N: usize = 4000;
    let mut handles = Vec::with_capacity(N);
    for _ in 0..N {
        handles.push(pool.alloc_arc(DropCounter(counter.clone())));
    }
    assert_eq!(pool.len(), N as u64);

    // Spread the handles across threads and drop them concurrently.
    let chunks: Vec<Vec<_>> = {
        let mut iter = handles.into_iter();
        (0..8).map(|_| (0..N / 8).filter_map(|_| iter.next()).collect()).collect()
    };
    thread::scope(|s| {
        for chunk in chunks {
            s.spawn(move || {
                for h in chunk {
                    drop(h);
                }
            });
        }
    });

    assert_eq!(counter.load(Ordering::SeqCst), N);
    assert_eq!(pool.len(), 0);
}

#[test]
#[cfg_attr(
    miri,
    ignore = "550k-allocation stress test is too slow under Miri; the CAS-retry paths are covered by loom"
)]
fn contended_free_list_exercises_cas_retries() {
    use std::thread;

    // chunk_size = 1 makes the main thread grow a chunk on essentially every
    // allocation, so the grow-splice CAS loop runs constantly; meanwhile worker
    // threads free a large batch, contending on the free-list head so both the
    // pop loop and the grow-splice loop retry.
    let pool = Pool::<u64>::builder().chunk_size(1).build();

    let batch: Vec<_> = (0..150_000u64).map(|i| pool.alloc_arc(i)).collect();
    let nthreads = 6;
    let mut parts: Vec<Vec<_>> = (0..nthreads).map(|_| Vec::new()).collect();
    for (i, a) in batch.into_iter().enumerate() {
        parts[i % nthreads].push(a);
    }

    thread::scope(|s| {
        for part in parts {
            s.spawn(move || {
                for a in part {
                    drop(a);
                }
            });
        }
        // Force continuous growth while the workers push freed slots.
        let mut held = Vec::with_capacity(400_000);
        for i in 0..400_000u64 {
            held.push(pool.alloc_box(i));
        }
    });

    assert!(pool.chunks_allocated() >= 1);
}

// ── allocator reentrancy ─────────────────────────────────────────────────

/// State shared between [`ReentrantAllocator`] and the tests driving it.
struct ReentryState {
    /// Weak, because the pool owns the allocator that reaches back to it.
    pool: RefCell<StdWeak<Pool<u64, ReentrantAllocator>>>,
    /// Set while a reentrant allocation is in flight. The nested allocation
    /// allocates again, and unguarded that recurses without end.
    active: Cell<bool>,
    /// Counts reentrant allocations, so a test can tell the hook actually ran.
    reentries: Cell<u32>,
    /// The value the reentrant allocation obtained. Held here rather than
    /// leaked so that both slots can be compared while live and then dropped,
    /// which is what exercises the free-list resolution the colliding chunk
    /// identities would corrupt.
    reentrant: RefCell<Option<PoolBox<u64, ReentrantAllocator>>>,
}

/// An allocator that allocates from the pool it serves, from inside
/// `allocate`.
///
/// This is the one window `Pool` cannot order away by construction: the chunk
/// count is read after the call precisely so that a nested `grow` publishes
/// first. Ref: docs/implementation/reentrancy.md.
struct ReentrantAllocator(StdRc<ReentryState>);

// SAFETY: allocation and deallocation forward unchanged to `Global`; the
// reentrant call between them only uses the pool's public API.
unsafe impl Allocator for ReentrantAllocator {
    fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, BackingAllocError> {
        let block = Global.allocate(layout)?;
        if !self.0.active.replace(true) {
            self.0.reentries.set(self.0.reentries.get() + 1);
            let target = self.0.pool.borrow().upgrade();
            if let Some(pool) = target {
                *self.0.reentrant.borrow_mut() = Some(pool.alloc_box(u64::MAX));
            }
            self.0.active.set(false);
        }
        Ok(block)
    }

    unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
        // SAFETY: forwarded under the caller's `Allocator` contract.
        unsafe { Global.deallocate(ptr, layout) };
    }
}

/// Builds a pool with chunk_size slots per chunk whose allocator re-enters it.
fn reentrant_pool_sized(chunk_size: u32, max_chunks: Option<u32>) -> (StdRc<ReentryState>, StdRc<Pool<u64, ReentrantAllocator>>) {
    let state = StdRc::new(ReentryState {
        pool: RefCell::new(StdWeak::new()),
        active: Cell::new(false),
        reentries: Cell::new(0),
        reentrant: RefCell::new(None),
    });
    let builder = Pool::<u64>::builder()
        .chunk_size(chunk_size)
        .allocator(ReentrantAllocator(StdRc::clone(&state)));
    let builder = match max_chunks {
        Some(max) => builder.max_chunks(max),
        None => builder,
    };
    let pool = StdRc::new(builder.build());
    *state.pool.borrow_mut() = StdRc::downgrade(&pool);
    (state, pool)
}

/// Builds a single-slot-per-chunk pool whose allocator re-enters it.
fn reentrant_pool(max_chunks: Option<u32>) -> (StdRc<ReentryState>, StdRc<Pool<u64, ReentrantAllocator>>) {
    reentrant_pool_sized(1, max_chunks)
}

#[test]
fn allocator_reentry_during_growth_yields_distinct_slots() {
    let (state, pool) = reentrant_pool(None);

    // Every allocation grows, so the reentrant call runs while the outer `grow`
    // is between its allocator call and its chunk publication. The outer must
    // derive its chunk identity from a count that already includes the nested
    // chunk, or both would claim one range of global slot indices and hand the
    // same slot to two live handles.
    // Ref: docs/implementation/reentrancy.md, "Growth".
    let outer = pool.alloc_box(1);
    let nested = state.reentrant.borrow_mut().take().unwrap();

    assert_eq!(state.reentries.get(), 1);
    assert_eq!(pool.chunks_allocated(), 2, "each of the two allocations grew its own chunk");
    assert_ne!(
        from_ref::<u64>(&outer),
        from_ref::<u64>(&nested),
        "the two chunks handed out one slot twice"
    );
    assert_eq!(*outer, 1);
    assert_eq!(*nested, u64::MAX);
    assert_eq!(pool.len(), 2);

    // Returning both slots resolves each global index back to the chunk that
    // owns it. Two chunks that had claimed one index range would send a slot
    // home to the wrong chunk.
    drop(outer);
    drop(nested);
    assert_eq!(pool.len(), 0);
    assert_eq!(pool.chunks_allocated(), 2, "returned slots are reused rather than dropped");
}

#[test]
fn allocator_reentry_during_growth_does_not_overshoot_the_chunk_cap() {
    let (state, pool) = reentrant_pool(Some(1));

    // The reentrant allocation consumes the pool's only chunk between the outer
    // call's two cap checks. Without the re-check the pool would overshoot by
    // the reentry depth, and an unbounded pool could derive slot indices that
    // reach the `FREE_END` sentinel.
    // Ref: docs/implementation/reentrancy.md, "Growth".
    let err = pool.try_alloc_box(1).unwrap_err();
    let nested = state.reentrant.borrow_mut().take().unwrap();

    assert!(err.is_capacity_exhausted());
    assert_eq!(state.reentries.get(), 1);
    assert_eq!(pool.chunks_allocated(), 1, "the cap bounds growth whatever the reentry depth");
    assert_eq!(*nested, u64::MAX, "the reentrant allocation consumed the pool's only chunk");
}

#[test]
fn a_full_pool_hands_out_a_slot_a_reentrant_allocation_left_free() {
    let (state, pool) = reentrant_pool_sized(2, Some(1));

    // The reentrant allocation consumes the pool's only chunk, so the outer
    // call cannot grow. That chunk's second slot is free, and capacity
    // exhaustion means no slot is available rather than no chunk is.
    // Ref: docs/implementation/reentrancy.md, "Growth".
    let outer = pool.alloc_box(1);
    let nested = state.reentrant.borrow_mut().take().unwrap();

    assert_eq!(state.reentries.get(), 1);
    assert_eq!(pool.chunks_allocated(), 1, "the cap held");
    assert_ne!(
        from_ref::<u64>(&outer),
        from_ref::<u64>(&nested),
        "both values occupy the one chunk"
    );
    assert_eq!(*outer, 1);
    assert_eq!(*nested, u64::MAX);
    assert_eq!(pool.len(), 2);

    // The chunk is genuinely full now, so the next allocation must fail.
    assert!(pool.try_alloc_box(2).unwrap_err().is_capacity_exhausted());

    drop(outer);
    drop(nested);
    assert_eq!(pool.len(), 0);
}
