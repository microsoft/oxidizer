// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Boundary tests for consume, split, range, and out-of-line threshold transitions.

use bytesbuf::BytesBuf;

#[test]
fn inline_to_out_of_line_size_steps() {
    for &size in &[1usize, 128, 1008, 1024, 4096, 16_384, 32_768, 65_520, 65_535, 65_536, 131_072] {
        let mut buf = BytesBuf::with_capacity(size);
        assert!(buf.remaining_capacity() >= size, "size {size}");
        buf.put_byte_repeated(0xAB, size);
        let view = buf.into_view();
        assert_eq!(view.len(), size);
        assert_eq!(view.first_slice()[0], 0xAB);
    }
}

#[test]
fn consume_checked_and_split_off_checked_boundaries() {
    let mut buf = BytesBuf::with_capacity(32);
    buf.put_slice(b"0123456789");
    assert!(buf.consume_checked(11).is_none());
    assert!(buf.consume_checked(0).unwrap().is_empty());
    assert_eq!(buf.consume(4), b"0123");
    assert_eq!(buf.consume(6), b"456789");
    assert!(buf.is_empty());

    let rem = buf.remaining_capacity();
    assert!(buf.split_off_remaining_checked(rem + 1).is_none());
    assert_eq!(buf.split_off_remaining(0).remaining_capacity(), 0);
    let rest = buf.split_off_remaining(rem);
    assert_eq!(buf.remaining_capacity(), 0);
    assert_eq!(rest.remaining_capacity(), rem);
}

#[test]
fn memory_guard_outlives_view_and_buffer() {
    let mut buf = BytesBuf::with_capacity(64);
    buf.put_slice(b"guarded");
    let view = buf.into_view();
    let ptr = view.first_slice().as_ptr();
    let guard = view.extend_lifetime();
    drop(view);
    // SAFETY: `guard` pins the backing memory block alive.
    let bytes = unsafe { std::slice::from_raw_parts(ptr, 7) };
    assert_eq!(bytes, b"guarded");
    drop(guard);
}

#[cfg(not(miri))]
mod global_dealloc_tracking {
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::cell::Cell;

    use bytesbuf::BytesBuf;

    struct CountingGlobal;

    thread_local! {
        static DEALLOC_COUNT: Cell<usize> = const { Cell::new(0) };
        static DEALLOC_BYTES: Cell<usize> = const { Cell::new(0) };
    }

    #[global_allocator]
    static GLOBAL: CountingGlobal = CountingGlobal;

    // SAFETY: Delegates directly to `System` while tracking thread-local deallocations.
    unsafe impl GlobalAlloc for CountingGlobal {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            // SAFETY: Valid layout forwarded to `System`.
            unsafe { System.alloc(layout) }
        }

        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            let _ = DEALLOC_COUNT.try_with(|c| c.set(c.get() + 1));
            let _ = DEALLOC_BYTES.try_with(|b| b.set(b.get() + layout.size()));
            // SAFETY: Valid pointer and layout forwarded to `System`.
            unsafe { System.dealloc(ptr, layout) }
        }

        unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
            // SAFETY: Valid layout forwarded to `System`.
            unsafe { System.alloc_zeroed(layout) }
        }

        unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
            // SAFETY: Valid pointer, layout, and size forwarded to `System`.
            unsafe { System.realloc(ptr, layout, new_size) }
        }
    }

    fn deallocs() -> (usize, usize) {
        (DEALLOC_COUNT.with(Cell::get), DEALLOC_BYTES.with(Cell::get))
    }

    #[test]
    fn global_inline_and_out_of_line_blocks_deallocate_on_final_drop() {
        // Warm one-time `nm` TLS initialization on a non-empty view before measuring.
        let _ = BytesBuf::from_slice(b"warmup").into_view();

        // 1. Small inline Global block (single-owner and cloned).
        let mut small = BytesBuf::with_capacity(64);
        small.put_slice(b"inline");
        let v1 = small.into_view();
        let v2 = v1.clone();
        let before_inline = deallocs();
        drop(v1);
        assert_eq!(deallocs(), before_inline, "cloned inline Global block must remain live");
        drop(v2);
        let after_inline = deallocs();
        assert_eq!(
            after_inline.0 - before_inline.0,
            1,
            "inline Global block must deallocate once on final drop"
        );
        assert!(
            after_inline.1 - before_inline.1 >= 64,
            "inline Global block deallocation must free full block"
        );

        // 2. Large out-of-line Global block (>= 64 KiB, data + boxed header = 2 deallocations).
        let mut large = BytesBuf::with_capacity(70_000);
        large.put_byte_repeated(0x7A, 70_000);
        let l1 = large.into_view();
        let l2 = l1.clone();
        let before_large = deallocs();
        drop(l1);
        assert_eq!(deallocs(), before_large, "cloned out-of-line Global block must remain live");
        drop(l2);
        let after_large = deallocs();
        assert_eq!(
            after_large.0 - before_large.0,
            2,
            "out-of-line Global block and header must both deallocate on final drop"
        );
        assert!(
            after_large.1 - before_large.1 >= 70_000,
            "out-of-line Global block deallocation must free full data allocation"
        );

        // 3. VectoredWrite::extend_lifetime keeps Global block alive after BytesBuf drops.
        let mut vw_buf = BytesBuf::with_capacity(64);
        let guard = {
            let vw = vw_buf.begin_vectored_write(Some(vw_buf.remaining_capacity()));
            vw.extend_lifetime()
        };
        let before_buf_drop = deallocs();
        drop(vw_buf);
        assert_eq!(deallocs(), before_buf_drop, "MemoryGuard from VectoredWrite must keep block alive");
        drop(guard);
        let after_guard_drop = deallocs();
        assert_eq!(after_guard_drop.0 - before_buf_drop.0, 1, "dropping MemoryGuard must release block");
    }
}
