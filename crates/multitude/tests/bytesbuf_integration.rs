// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Tests for the bytesbuf integration module.

#![cfg(feature = "bytesbuf")]
#![allow(clippy::unwrap_used, reason = "test code")]

mod common;

use std::thread;

use multitude::Arena;

#[test]
fn reserve_and_consume_basic() {
    let arena = Arena::new();
    let mut buf = arena.reserve(64);
    buf.put_slice(*b"hello");
    let view = buf.consume_all();
    assert_eq!(view.len(), 5);
    assert_eq!(view, b"hello");
}

/// The last `BlockRef` drop releases the chunk hold.
#[test]
fn reserve_drop_releases_arena_chunk_hold() {
    let alloc = common::SendTrackingAllocator::new();
    {
        let arena = Arena::builder_in(alloc.clone()).build();
        let buf = arena.reserve(64);
        drop(buf);
    }
    assert_eq!(
        alloc.live_chunks(),
        0,
        "BlockRef::drop last-drop branch must release the chunk hold"
    );
    assert_eq!(alloc.live_bytes(), 0);
}

#[test]
fn reserve_exact_size() {
    let arena = Arena::new();
    let mut buf1 = arena.reserve(5);
    assert_eq!(buf1.remaining_capacity(), 5);
    let mut buf2 = arena.reserve(5);
    assert_eq!(buf2.remaining_capacity(), 5);

    buf1.put_slice(*b"exact");
    assert_eq!(buf1.remaining_capacity(), 0);
    buf2.put_slice(*b"other");
    assert_eq!(buf2.remaining_capacity(), 0);

    let view1 = buf1.consume_all();
    let view2 = buf2.consume_all();
    assert_eq!(view1, b"exact");
    assert_eq!(view2, b"other");

    // Verify `alloc_uninit_slice_arc(min_bytes)` passes exact `min_bytes` (neither `min_bytes - 1`
    // nor `min_bytes + 1`): in a single bump chunk, the allocation stride for 65 bytes must
    // strictly exceed the allocation stride for 64 bytes (since 64 is aligned to the chunk's
    // Arc header alignment, `64 + 1` crosses an alignment boundary while `65 - 1` drops below it).
    let arena_stride = Arena::builder().with_capacity(64 * 1024).build();
    let mut b64_a = arena_stride.reserve(64);
    let mut b64_b = arena_stride.reserve(64);
    let mut b65_a = arena_stride.reserve(65);
    let mut b65_b = arena_stride.reserve(65);
    let p64_a = b64_a.first_unfilled_slice().as_ptr().addr();
    let p64_b = b64_b.first_unfilled_slice().as_ptr().addr();
    let p65_a = b65_a.first_unfilled_slice().as_ptr().addr();
    let p65_b = b65_b.first_unfilled_slice().as_ptr().addr();
    let stride_64 = p64_b.abs_diff(p64_a);
    let stride_65 = p65_b.abs_diff(p65_a);
    assert!(
        stride_65 > stride_64,
        "65-byte arena reserve stride ({stride_65}) must exceed 64-byte stride ({stride_64})"
    );
}

#[test]
fn reserve_large() {
    let arena = Arena::new();
    let mut buf = arena.reserve(4096);
    for chunk_idx in 0..16u8 {
        let mut chunk = [0u8; 256];
        for (i, byte) in chunk.iter_mut().enumerate() {
            *byte = u8::try_from((usize::from(chunk_idx) * 256 + i) % 256).unwrap();
        }
        buf.put_slice(chunk);
    }
    let view = buf.consume_all();
    assert_eq!(view.len(), 4096);
    let slice = view.first_slice();
    assert!(slice.len() >= 256);
    assert_eq!(slice[0], 0);
    assert_eq!(slice[255], 255);
}

#[test]
fn reserve_zero_returns_empty_buf() {
    let arena = Arena::new();
    let mut buf = arena.reserve(0);
    let view = buf.consume_all();
    assert!(view.is_empty());
}

#[test]
fn multiple_reserves_independent() {
    let arena = Arena::new();
    let mut buf1 = arena.reserve(32);
    let mut buf2 = arena.reserve(32);

    buf1.put_slice(*b"first");
    buf2.put_slice(*b"second");

    let v1 = buf1.consume_all();
    let v2 = buf2.consume_all();
    assert_eq!(v1, b"first");
    assert_eq!(v2, b"second");
}

#[test]
fn view_outlives_arena() {
    let view;
    {
        let arena = Arena::new();

        let mut buf = arena.reserve(32);
        buf.put_slice(*b"persist");
        view = buf.consume_all();
    }
    assert_eq!(view, b"persist");
}

#[test]
fn view_clone_shares_data() {
    let arena = Arena::new();
    let mut buf = arena.reserve(32);
    buf.put_slice(*b"shared");
    let v1 = buf.consume_all();
    let v2 = v1.clone();
    assert_eq!(v1.len(), v2.len());
    assert_eq!(v1.first_slice(), v2.first_slice());
}

#[test]
fn view_clone_outlives_original() {
    let arena = Arena::new();
    let mut buf = arena.reserve(32);
    buf.put_slice(*b"cloned");
    let v1 = buf.consume_all();
    let v2 = v1.clone();
    drop(v1);
    assert_eq!(v2, b"cloned");
}

#[test]
fn stress_many_reserves() {
    let arena = Arena::new();
    let mut views = Vec::new();
    for i in 0u32..100 {
        let mut buf = arena.reserve(16);
        buf.put_slice(i.to_le_bytes());
        views.push(buf.consume_all());
    }
    for (i, view) in views.iter().enumerate() {
        let expected = u32::try_from(i).unwrap().to_le_bytes();
        assert_eq!(view.first_slice(), &expected[..]);
    }
}

#[test]
fn view_send_across_thread() {
    let arena = Arena::new();
    let mut buf = arena.reserve(32);
    buf.put_slice(*b"thread-safe");
    let view = buf.consume_all();

    let h = thread::spawn(move || {
        assert_eq!(view, b"thread-safe");
        view.len()
    });
    assert_eq!(h.join().unwrap(), 11);
}

#[test]
fn arena_implements_memory_trait() {
    let arena = Arena::new();
    let mut buf = arena.reserve(16);
    buf.put_slice(*b"trait");
    let view = buf.consume_all();
    assert_eq!(view, b"trait");
}

#[test]
fn single_ref_drop_cleanup() {
    let arena = Arena::new();
    let mut buf = arena.reserve(16);
    buf.put_slice(*b"drop me");
    let view = buf.consume_all();
    drop(view);
}

#[test]
fn single_ref_drop_after_arena_dropped() {
    let view;
    {
        let arena = Arena::new();

        let mut buf = arena.reserve(16);
        buf.put_slice(*b"outlive");
        view = buf.consume_all();
    }
    assert_eq!(view, b"outlive");
    drop(view); // exercises full cleanup with arena gone
}

mod buffer_lifetimes_and_failures {
    #![allow(clippy::items_after_statements, reason = "test-local types are declared near use")]
    #![allow(clippy::clone_on_ref_ptr, reason = "tests exercise method-call clone syntax")]
    #![allow(dead_code, reason = "helper fields preserve test layouts")]
    #![allow(unfulfilled_lint_expectations, reason = "expectations depend on active features")]
    #![allow(clippy::undocumented_unsafe_blocks, reason = "unsafe test setup is documented at each call site")]
    #![allow(clippy::multiple_unsafe_ops_per_block, reason = "tests group related unsafe operations")]
    #![allow(clippy::cast_possible_truncation, reason = "test values fit the target type")]
    #![allow(clippy::cast_sign_loss, reason = "test values are non-negative")]
    #![allow(clippy::empty_drop, reason = "empty Drop impls mark drop-sensitive types")]
    #![allow(clippy::assertions_on_result_states, reason = "tests assert error returns directly")]
    #![allow(clippy::empty_line_after_doc_comments, reason = "test documentation is adjacent to declarations")]
    use multitude::Arena;

    #[expect(unused_imports, reason = "common helpers are feature-dependent")]
    use crate::common;

    #[test]
    fn bytesbuf_drop_releases_arena_chunk() {
        use core::sync::atomic::{AtomicIsize, Ordering};
        use std::sync::Arc as StdArc;

        use allocator_api2::alloc::{AllocError, Allocator, Global, Layout};

        #[derive(Clone)]
        struct CountingAllocator {
            live: StdArc<AtomicIsize>,
        }
        // SAFETY: forwards to Global; counter is atomic.
        unsafe impl Allocator for CountingAllocator {
            fn allocate(&self, layout: Layout) -> Result<core::ptr::NonNull<[u8]>, AllocError> {
                let p = Global.allocate(layout)?;
                self.live.fetch_add(1, Ordering::Relaxed);
                Ok(p)
            }
            unsafe fn deallocate(&self, ptr: core::ptr::NonNull<u8>, layout: Layout) {
                // SAFETY: caller's contract.
                unsafe { Global.deallocate(ptr, layout) };
                self.live.fetch_sub(1, Ordering::Relaxed);
            }
        }

        let live = StdArc::new(AtomicIsize::new(0));
        let alloc = CountingAllocator {
            live: StdArc::clone(&live),
        };
        let arena = Arena::builder().allocator_in(alloc).build();

        {
            let mut buf = arena.reserve(4 * 1024);
            buf.put_slice([0_u8; 4 * 1024]);
            let view = buf.consume_all();
            assert_eq!(view.len(), 4 * 1024);
            drop(view);
        }
        drop(arena);

        assert_eq!(live.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn bytesbuf_reserve_refill_failure_through_allocate_shared_layout() {
        let alloc = common::SendFailingAllocator::new(1);
        let arena = Arena::builder_in(alloc).max_normal_alloc(4096).try_build().unwrap();
        // Reserve until a fresh chunk is required and allocator failure panics.
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            for _ in 0..32 {
                let _ = arena.reserve(2048);
            }
        }));
        assert!(result.is_err(), "expected bytesbuf reserve to fail eventually");
    }
}
